//! What all resumable streams of one link side share: each kind's streams
//! and bytes, and the bytes they hold unacknowledged, bounded by a budget.

use switchy_thread::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use switchy_async::sync::watch;

use super::wire::len_u64;
use super::{KindId, ResumeConfig};
use crate::observe::{ResumableKindReport, ResumableReport};

/// One kind's counters.
#[derive(Debug)]
struct KindCounters {
    id: KindId,
    name: String,
    open: AtomicU64,
    opened: AtomicU64,
    sent: AtomicU64,
    received: AtomicU64,
    buffered: AtomicUsize,
    held_back: AtomicU64,
}

/// What all resumable streams of one link side share.
///
/// It counts each kind's streams and bytes, and the bytes they hold
/// unacknowledged together, bounded by [`ResumeConfig::link_budget`]. Past
/// the budget each stream sends at most
/// one frame at a time until acknowledgements free some, so every stream
/// still moves.
///
/// A link keeps its own ([`crate::Link::resumable_report`]); the
/// lower-level [`super::open`] and [`super::Acceptor`] take one.
#[derive(Debug)]
pub struct Ledger {
    buffered: AtomicUsize,
    budget: usize,
    /// Bumped whenever acknowledgements free buffered bytes, for streams
    /// waiting on the budget.
    pub(super) freed: watch::Sender<u64>,
    kinds: Vec<KindCounters>,
}

impl Default for Ledger {
    fn default() -> Self {
        Self::new(&ResumeConfig::default())
    }
}

impl Ledger {
    /// A ledger for `config`'s kinds and link budget.
    #[must_use]
    pub fn new(config: &ResumeConfig) -> Self {
        Self {
            buffered: AtomicUsize::new(0),
            budget: config.link_budget,
            freed: watch::channel(0).0,
            kinds: config
                .kinds
                .iter()
                .map(|kind| KindCounters {
                    id: kind.id,
                    name: kind.name.clone(),
                    open: AtomicU64::new(0),
                    opened: AtomicU64::new(0),
                    sent: AtomicU64::new(0),
                    received: AtomicU64::new(0),
                    buffered: AtomicUsize::new(0),
                    held_back: AtomicU64::new(0),
                })
                .collect(),
        }
    }

    /// The index of `kind`'s counters, when the ledger counts it.
    pub(super) fn index(&self, kind: KindId) -> Option<usize> {
        self.kinds.iter().position(|counters| counters.id == kind)
    }

    /// The counters at `index` (from [`Self::index`]), or `None` for an
    /// index of another ledger.
    fn at(&self, index: usize) -> Option<&KindCounters> {
        self.kinds.get(index)
    }

    pub(super) fn opened(&self, index: usize) {
        if let Some(counters) = self.at(index) {
            counters.open.fetch_add(1, Relaxed);
            counters.opened.fetch_add(1, Relaxed);
        }
    }

    pub(super) fn closed(&self, index: usize) {
        if let Some(counters) = self.at(index) {
            counters.open.fetch_sub(1, Relaxed);
        }
    }

    /// `count` bytes written by an application of the kind at `index`,
    /// held until acknowledged.
    pub(super) fn hold(&self, index: usize, count: usize) {
        if let Some(counters) = self.at(index) {
            counters.sent.fetch_add(len_u64(count), Relaxed);
            counters.buffered.fetch_add(count, Relaxed);
        }
        self.buffered.fetch_add(count, Relaxed);
    }

    /// `count` held bytes of the kind at `index` acknowledged (or dropped
    /// with their stream).
    pub(super) fn release(&self, index: usize, count: usize) {
        if count == 0 {
            return;
        }
        if let Some(counters) = self.at(index) {
            counters.buffered.fetch_sub(count, Relaxed);
        }
        self.buffered.fetch_sub(count, Relaxed);
        self.freed
            .send_modify(|freed| *freed = freed.wrapping_add(1));
    }

    pub(super) fn delivered(&self, index: usize, count: usize) {
        if let Some(counters) = self.at(index) {
            counters.received.fetch_add(len_u64(count), Relaxed);
        }
    }

    /// A stream of the kind at `index` began (`true`) or stopped holding
    /// data back.
    pub(super) fn held_back(&self, index: usize, held: bool) {
        if let Some(counters) = self.at(index) {
            if held {
                counters.held_back.fetch_add(1, Relaxed);
            } else {
                counters.held_back.fetch_sub(1, Relaxed);
            }
        }
    }

    /// Whether the streams hold less than the budget.
    pub(super) fn has_room(&self) -> bool {
        self.buffered.load(Relaxed) < self.budget
    }

    /// Bytes held unacknowledged now, every stream together.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.buffered.load(Relaxed)
    }

    /// Every kind's streams and bytes now.
    #[must_use]
    pub fn report(&self) -> ResumableReport {
        ResumableReport {
            buffered: len_u64(self.buffered()),
            budget: len_u64(self.budget),
            kinds: self
                .kinds
                .iter()
                .map(|counters| ResumableKindReport {
                    id: counters.id,
                    kind: counters.name.clone(),
                    open: counters.open.load(Relaxed),
                    opened: counters.opened.load(Relaxed),
                    bytes_sent: counters.sent.load(Relaxed),
                    bytes_received: counters.received.load(Relaxed),
                    buffered: len_u64(counters.buffered.load(Relaxed)),
                    held_back: counters.held_back.load(Relaxed),
                })
                .collect(),
        }
    }
}
