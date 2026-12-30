//! Per-node counters, readable while the pipeline runs.

use std::{
    collections::BTreeMap,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
    time::Duration,
};

use moosicbox_audio_pipeline_models::NodeId;
use switchy_thread::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::{
    item::{Data, Format},
    node::NodeDescriptor,
};

/// Counters for one node, cumulative since the pipeline started.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeStats {
    /// Packets or frames received.
    pub items_in: u64,
    /// Packets or frames emitted.
    pub items_out: u64,
    /// Bytes of packets received.
    pub bytes_in: u64,
    /// Bytes of packets emitted.
    pub bytes_out: u64,
    /// Time spent inside the node.
    pub busy: Duration,
    /// The longest single call into the node.
    pub max_call: Duration,
    /// Errors the node recovered from (for example skipped corrupt packets).
    pub recovered_errors: u64,
    /// The most recent error message, recovered or fatal.
    pub last_error: Option<String>,
}

/// A node's live counters: updated by the segment that runs it, read by snapshots at any
/// time.
///
/// They use `std` atomics rather than simulated ones: they never steer control flow, so
/// they are not switch points under the simulator.
#[derive(Debug, Default)]
pub struct NodeStatsCell {
    items_in: AtomicU64,
    items_out: AtomicU64,
    bytes_in: AtomicU64,
    bytes_out: AtomicU64,
    busy_nanos: AtomicU64,
    max_call_nanos: AtomicU64,
    recovered_errors: AtomicU64,
    last_error: Mutex<Option<String>>,
}

impl NodeStatsCell {
    pub(crate) fn record_in(&self, data: &Data) {
        self.items_in.fetch_add(1, Ordering::Relaxed);
        self.bytes_in.fetch_add(data.byte_len(), Ordering::Relaxed);
    }

    pub(crate) fn record_out(&self, data: &Data) {
        self.items_out.fetch_add(1, Ordering::Relaxed);
        self.bytes_out.fetch_add(data.byte_len(), Ordering::Relaxed);
    }

    pub(crate) fn record_call(&self, time: Duration) {
        let nanos = u64::try_from(time.as_nanos()).unwrap_or(u64::MAX);
        self.busy_nanos.fetch_add(nanos, Ordering::Relaxed);
        self.max_call_nanos.fetch_max(nanos, Ordering::Relaxed);
    }

    /// Counts an error the node recovered from.
    pub fn record_recovered_error(&self, message: impl Into<String>) {
        self.recovered_errors.fetch_add(1, Ordering::Relaxed);
        self.set_last_error(message.into());
    }

    pub(crate) fn set_last_error(&self, message: String) {
        *lock(&self.last_error) = Some(message);
    }

    /// The counters as of now.
    #[must_use]
    pub fn snapshot(&self) -> NodeStats {
        NodeStats {
            items_in: self.items_in.load(Ordering::Relaxed),
            items_out: self.items_out.load(Ordering::Relaxed),
            bytes_in: self.bytes_in.load(Ordering::Relaxed),
            bytes_out: self.bytes_out.load(Ordering::Relaxed),
            busy: Duration::from_nanos(self.busy_nanos.load(Ordering::Relaxed)),
            max_call: Duration::from_nanos(self.max_call_nanos.load(Ordering::Relaxed)),
            recovered_errors: self.recovered_errors.load(Ordering::Relaxed),
            last_error: lock(&self.last_error).clone(),
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One node's identity, negotiated output, and counters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeSnapshot {
    /// What the node is.
    pub descriptor: NodeDescriptor,
    /// The format of what it emits, once negotiated (`None` for sinks).
    pub output: Option<Format>,
    /// Its counters.
    pub stats: NodeStats,
}

struct NodeEntry {
    descriptor: NodeDescriptor,
    output: Option<Format>,
    stats: Arc<NodeStatsCell>,
}

/// Every node of a pipeline, including converters inserted while it runs, shared by its
/// segments and its handle.
pub struct NodeTable {
    nodes: Mutex<BTreeMap<NodeId, NodeEntry>>,
    next_id: AtomicU32,
}

impl NodeTable {
    /// An empty table whose newly allocated ids start at `next_id`.
    #[allow(clippy::missing_const_for_fn)] // the simulator's Mutex::new is not const
    pub fn new(next_id: u32) -> Self {
        Self {
            nodes: Mutex::new(BTreeMap::new()),
            next_id: AtomicU32::new(next_id),
        }
    }

    pub fn allocate(&self) -> NodeId {
        NodeId(self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    pub fn insert(&self, id: NodeId, descriptor: NodeDescriptor, stats: Arc<NodeStatsCell>) {
        lock(&self.nodes).insert(
            id,
            NodeEntry {
                descriptor,
                output: None,
                stats,
            },
        );
    }

    pub fn remove(&self, id: NodeId) {
        lock(&self.nodes).remove(&id);
    }

    pub fn set_output(&self, id: NodeId, format: &Format) {
        if let Some(entry) = lock(&self.nodes).get_mut(&id) {
            entry.output = Some(format.clone());
        }
    }

    pub fn stats(&self, id: NodeId) -> Option<Arc<NodeStatsCell>> {
        lock(&self.nodes)
            .get(&id)
            .map(|entry| Arc::clone(&entry.stats))
    }

    pub fn snapshot(&self) -> BTreeMap<NodeId, NodeSnapshot> {
        lock(&self.nodes)
            .iter()
            .map(|(id, entry)| {
                (
                    *id,
                    NodeSnapshot {
                        descriptor: entry.descriptor.clone(),
                        output: entry.output.clone(),
                        stats: entry.stats.snapshot(),
                    },
                )
            })
            .collect()
    }
}
