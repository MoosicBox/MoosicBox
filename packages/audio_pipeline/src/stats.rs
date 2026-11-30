//! Lock-free per-node counters, readable while the pipeline runs.

use std::sync::atomic::{AtomicU64, Ordering};

use moosicbox_audio_pipeline_models::NodeStats;
use switchy_thread::sync::Mutex;

use crate::item::Data;

/// A node's counters. Updated by the segment that runs the node (relaxed atomics: one
/// increment per item per counter), read by snapshots at any time.
///
/// Counters use `std` atomics rather than simulated ones: they never steer control flow,
/// so they are not switch points under the simulator.
#[derive(Debug, Default)]
pub struct NodeStatsCell {
    items_in: AtomicU64,
    items_out: AtomicU64,
    frames_in: AtomicU64,
    frames_out: AtomicU64,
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
        self.frames_in.fetch_add(data.frames(), Ordering::Relaxed);
        self.bytes_in.fetch_add(data.byte_len(), Ordering::Relaxed);
    }

    pub(crate) fn record_block_in(&self, block: &crate::buffer::AudioBlock) {
        self.items_in.fetch_add(1, Ordering::Relaxed);
        self.frames_in
            .fetch_add(block.frames() as u64, Ordering::Relaxed);
    }

    pub(crate) fn record_out(&self, data: &Data) {
        self.items_out.fetch_add(1, Ordering::Relaxed);
        self.frames_out.fetch_add(data.frames(), Ordering::Relaxed);
        self.bytes_out.fetch_add(data.byte_len(), Ordering::Relaxed);
    }

    /// Records one timed call, standing for the [`TIMED_STEP_INTERVAL`] steps it samples.
    ///
    /// [`TIMED_STEP_INTERVAL`]: crate::segment::TIMED_STEP_INTERVAL
    pub(crate) fn record_call(&self, nanos: u64) {
        self.busy_nanos.fetch_add(
            nanos.saturating_mul(crate::segment::TIMED_STEP_INTERVAL),
            Ordering::Relaxed,
        );
        self.max_call_nanos.fetch_max(nanos, Ordering::Relaxed);
    }

    /// Counts an error the node recovered from.
    pub fn record_recovered_error(&self, message: impl Into<String>) {
        self.recovered_errors.fetch_add(1, Ordering::Relaxed);
        self.set_last_error(message.into());
    }

    pub(crate) fn set_last_error(&self, message: String) {
        *self
            .last_error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(message);
    }

    /// The counters as of now.
    #[must_use]
    pub fn snapshot(&self) -> NodeStats {
        NodeStats {
            items_in: self.items_in.load(Ordering::Relaxed),
            items_out: self.items_out.load(Ordering::Relaxed),
            frames_in: self.frames_in.load(Ordering::Relaxed),
            frames_out: self.frames_out.load(Ordering::Relaxed),
            bytes_in: self.bytes_in.load(Ordering::Relaxed),
            bytes_out: self.bytes_out.load(Ordering::Relaxed),
            busy_nanos: self.busy_nanos.load(Ordering::Relaxed),
            max_call_nanos: self.max_call_nanos.load(Ordering::Relaxed),
            recovered_errors: self.recovered_errors.load(Ordering::Relaxed),
            last_error: self
                .last_error
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        }
    }
}
