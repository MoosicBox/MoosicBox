//! Bounded, epoch-aware queues: the only hand-off between segments.
//!
//! Capacity is counted in cost units (frames for decoded audio, bytes otherwise; events
//! cost nothing), so memory is bounded by duration or size rather than item count. Each
//! entry carries the epoch it was produced in: a flush drops entries from older epochs, and
//! later pushes from them are discarded on arrival. Both keep format events, so the consumer
//! always knows the current format, and retractions, which release a device held for them.
//!
//! Both ends can block (a segment thread) or poll (an async task), in any combination.

use std::{
    collections::VecDeque,
    sync::atomic::{AtomicU64, Ordering},
    task::{Context, Poll, Waker},
    time::Duration,
};

use moosicbox_audio_pipeline_models::{CostUnit, Epoch, PortKind, QueueId, QueueStats};
use switchy_thread::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use crate::{
    error::{PipelineError, Result},
    item::{Data, Item, StreamEvent},
    sync::{register, wake_all},
};

/// How a queue ended.
#[derive(Debug, Clone)]
enum Closed {
    /// The producer finished normally.
    Ended,
    /// The pipeline failed or was stopped.
    Failed(PipelineError),
}

struct Entry {
    epoch: Epoch,
    cost: u64,
    item: Item,
}

struct State {
    entries: VecDeque<Entry>,
    cost: u64,
    min_epoch: Epoch,
    closed: Option<Closed>,
    /// A blocked consumer should return so its runner can handle a command.
    interrupted: bool,
    /// A blocked producer should return so its runner can handle a command.
    producer_interrupted: bool,
    consumer_wakers: Vec<Waker>,
    producer_wakers: Vec<Waker>,
}

#[derive(Default)]
struct Counters {
    high_watermark: AtomicU64,
    pushes: AtomicU64,
    pops: AtomicU64,
    producer_waits: AtomicU64,
    consumer_waits: AtomicU64,
    flushed_items: AtomicU64,
    dropped_items: AtomicU64,
    len: AtomicU64,
}

/// A bounded queue of items between two segments.
pub struct BoundedQueue {
    id: QueueId,
    unit: CostUnit,
    /// Grows only, under the lock of `state`.
    capacity: AtomicU64,
    state: Mutex<State>,
    not_full: Condvar,
    not_empty: Condvar,
    counters: Counters,
}

impl std::fmt::Debug for BoundedQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundedQueue")
            .field("id", &self.id)
            .field("unit", &self.unit)
            .field("capacity", &self.capacity())
            .finish_non_exhaustive()
    }
}

/// What [`BoundedQueue::pop_interruptible`] returned.
#[derive(Debug)]
pub enum Popped {
    /// The next item and its epoch.
    Item(Epoch, Item),
    /// The producer ended and everything was consumed.
    End,
    /// [`BoundedQueue::interrupt_consumer`] was called while waiting.
    Interrupted,
}

/// The cost unit for a queue carrying `kind` data.
#[must_use]
pub const fn unit_for(kind: PortKind) -> CostUnit {
    match kind {
        PortKind::Pcm => CostUnit::Frames,
        PortKind::Bytes | PortKind::Packets => CostUnit::Bytes,
    }
}

const fn cost_of(item: &Item) -> u64 {
    match item {
        Item::Data(Data::Pcm(block)) => block.frames() as u64,
        Item::Data(data) => data.byte_len(),
        Item::Event(_) => 0,
    }
}

/// Whether the consumer needs `item` even from an epoch that is over: a format is announced
/// only once, and a device may be held until it sees a retraction.
const fn outlives_flush(item: &Item) -> bool {
    matches!(
        item,
        Item::Event(StreamEvent::Format(_) | StreamEvent::Retract { .. })
    )
}

impl BoundedQueue {
    /// An empty queue holding up to `capacity` `unit`s (at least one item is always
    /// accepted, however large).
    #[must_use]
    pub fn new(id: QueueId, unit: CostUnit, capacity: u64) -> Self {
        Self {
            id,
            unit,
            capacity: AtomicU64::new(capacity),
            state: Mutex::new(State {
                entries: VecDeque::new(),
                cost: 0,
                min_epoch: Epoch::INITIAL,
                closed: None,
                interrupted: false,
                producer_interrupted: false,
                consumer_wakers: vec![],
                producer_wakers: vec![],
            }),
            not_full: Condvar::new(),
            not_empty: Condvar::new(),
            counters: Counters::default(),
        }
    }

    /// The queue's id.
    #[must_use]
    pub const fn id(&self) -> QueueId {
        self.id
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn capacity(&self) -> u64 {
        self.capacity.load(Ordering::Relaxed)
    }

    /// Makes room for `capacity` units, if there is less.
    pub(crate) fn grow(&self, capacity: u64) {
        let mut state = self.lock();
        self.capacity.fetch_max(capacity, Ordering::Relaxed);
        let mut wakers = std::mem::take(&mut state.producer_wakers);
        drop(state);
        self.not_full.notify_all();
        wake_all(&mut wakers);
    }

    /// The cost of what is queued, and whether nothing more will be.
    pub(crate) fn queued(&self) -> (u64, bool) {
        let state = self.lock();
        (state.cost, state.closed.is_some())
    }

    fn has_room(&self, state: &State) -> bool {
        state.entries.is_empty() || state.cost < self.capacity()
    }

    fn closed_error(closed: &Closed) -> PipelineError {
        match closed {
            Closed::Ended => PipelineError::new(
                crate::error::ErrorKind::Closed,
                "pushed to a queue whose producer already ended",
            ),
            Closed::Failed(error) => error.clone(),
        }
    }

    fn enqueue(&self, mut state: MutexGuard<'_, State>, epoch: Epoch, item: Item) {
        if epoch < state.min_epoch && !outlives_flush(&item) {
            self.counters.flushed_items.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let cost = cost_of(&item);
        state.entries.push_back(Entry { epoch, cost, item });
        state.cost += cost;
        self.counters.pushes.fetch_add(1, Ordering::Relaxed);
        self.counters.len.store(state.cost, Ordering::Relaxed);
        self.counters
            .high_watermark
            .fetch_max(state.cost, Ordering::Relaxed);
        let mut wakers = std::mem::take(&mut state.consumer_wakers);
        drop(state);
        self.not_empty.notify_one();
        wake_all(&mut wakers);
    }

    /// Pushes `item` produced in `epoch`, blocking while the queue is full.
    ///
    /// # Errors
    ///
    /// * If the queue was closed (the error it was closed with, or `Closed`)
    // The guard moves into `enqueue`, which releases it before waking the consumer.
    #[allow(clippy::significant_drop_tightening)]
    pub fn push_blocking(&self, epoch: Epoch, item: Item) -> Result<()> {
        let mut state = self.lock();
        let mut waited = false;
        loop {
            if let Some(closed) = &state.closed {
                let error = Self::closed_error(closed);
                drop(state);
                return Err(error);
            }
            if epoch < state.min_epoch || self.has_room(&state) {
                break;
            }
            if !waited {
                waited = true;
                self.counters.producer_waits.fetch_add(1, Ordering::Relaxed);
            }
            state = self
                .not_full
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        self.enqueue(state, epoch, item);
        Ok(())
    }

    /// [`BoundedQueue::push_blocking`], except that [`BoundedQueue::interrupt_producer`]
    /// while waiting for room hands `item` back (`Ok(Some(item))`, not pushed), so the
    /// producer's runner can handle a command first.
    ///
    /// # Errors
    ///
    /// * If the queue was closed (the error it was closed with, or `Closed`)
    #[allow(clippy::significant_drop_tightening)]
    pub fn push_interruptible(&self, epoch: Epoch, item: Item) -> Result<Option<Item>> {
        let mut state = self.lock();
        let mut waited = false;
        loop {
            if let Some(closed) = &state.closed {
                let error = Self::closed_error(closed);
                drop(state);
                return Err(error);
            }
            if epoch < state.min_epoch || self.has_room(&state) {
                break;
            }
            if state.producer_interrupted {
                state.producer_interrupted = false;
                return Ok(Some(item));
            }
            if !waited {
                waited = true;
                self.counters.producer_waits.fetch_add(1, Ordering::Relaxed);
            }
            state = self
                .not_full
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        self.enqueue(state, epoch, item);
        Ok(None)
    }

    /// Makes a producer blocked in [`BoundedQueue::push_interruptible`] return its item
    /// (once), so its runner can handle a command.
    pub fn interrupt_producer(&self) {
        let mut state = self.lock();
        state.producer_interrupted = true;
        drop(state);
        self.not_full.notify_all();
    }

    /// Polls until the queue has room for another item (async producers reserve, then
    /// [`BoundedQueue::push_now`] one pull's output, overshooting by at most that much).
    ///
    /// # Errors
    ///
    /// * If the queue was closed
    pub fn poll_reserve(&self, cx: &Context<'_>) -> Poll<Result<()>> {
        let mut state = self.lock();
        if let Some(closed) = &state.closed {
            return Poll::Ready(Err(Self::closed_error(closed)));
        }
        if self.has_room(&state) {
            return Poll::Ready(Ok(()));
        }
        self.counters.producer_waits.fetch_add(1, Ordering::Relaxed);
        register(&mut state.producer_wakers, cx.waker());
        Poll::Pending
    }

    /// Pushes without waiting: when the queue is full, the oldest data entries are dropped
    /// (events are kept) until there is room. For lossy consumers that must never slow the
    /// producer.
    ///
    /// # Errors
    ///
    /// * If the queue was closed
    // The guard moves into `enqueue`, which releases it before waking the consumer.
    #[allow(clippy::significant_drop_tightening)]
    pub fn push_dropping_oldest(&self, epoch: Epoch, item: Item) -> Result<()> {
        let mut state = self.lock();
        if let Some(closed) = &state.closed {
            let error = Self::closed_error(closed);
            drop(state);
            return Err(error);
        }
        while !self.has_room(&state) {
            let Some(index) = state
                .entries
                .iter()
                .position(|entry| matches!(entry.item, Item::Data(_)))
            else {
                break;
            };
            if let Some(entry) = state.entries.remove(index) {
                state.cost -= entry.cost;
                self.counters.dropped_items.fetch_add(1, Ordering::Relaxed);
            }
        }
        self.enqueue(state, epoch, item);
        Ok(())
    }

    /// Pushes without waiting for room.
    ///
    /// # Errors
    ///
    /// * If the queue was closed
    // The guard moves into `enqueue`, which releases it before waking the consumer.
    #[allow(clippy::significant_drop_tightening)]
    pub fn push_now(&self, epoch: Epoch, item: Item) -> Result<()> {
        let state = self.lock();
        if let Some(closed) = &state.closed {
            let error = Self::closed_error(closed);
            drop(state);
            return Err(error);
        }
        self.enqueue(state, epoch, item);
        Ok(())
    }

    fn dequeue(&self, mut state: MutexGuard<'_, State>) -> Option<(Epoch, Item)> {
        let entry = state.entries.pop_front()?;
        state.cost -= entry.cost;
        self.counters.pops.fetch_add(1, Ordering::Relaxed);
        self.counters.len.store(state.cost, Ordering::Relaxed);
        let mut wakers = std::mem::take(&mut state.producer_wakers);
        drop(state);
        self.not_full.notify_one();
        wake_all(&mut wakers);
        Some((entry.epoch, entry.item))
    }

    /// Pops the next item and its epoch, blocking while the queue is empty. `Ok(None)` once
    /// the producer has ended and everything was consumed.
    ///
    /// # Errors
    ///
    /// * If the queue was closed with an error (after nothing older remains)
    pub fn pop_blocking(&self) -> Result<Option<(Epoch, Item)>> {
        loop {
            match self.pop_interruptible()? {
                Popped::Item(epoch, item) => return Ok(Some((epoch, item))),
                Popped::End => return Ok(None),
                Popped::Interrupted => {}
            }
        }
    }

    /// Like [`BoundedQueue::pop_blocking`], but also returns
    /// [`Popped::Interrupted`] when [`BoundedQueue::interrupt_consumer`] is called while it
    /// waits.
    ///
    /// # Errors
    ///
    /// * If the queue was closed with an error
    pub fn pop_interruptible(&self) -> Result<Popped> {
        self.pop(None)
    }

    /// Like [`BoundedQueue::pop_interruptible`], but also returns [`Popped::Interrupted`]
    /// when nothing arrives within `timeout`.
    ///
    /// # Errors
    ///
    /// * If the queue was closed with an error
    pub(crate) fn pop_within(&self, timeout: Duration) -> Result<Popped> {
        self.pop(Some(timeout))
    }

    fn pop(&self, timeout: Option<Duration>) -> Result<Popped> {
        let mut state = self.lock();
        let mut waited = false;
        loop {
            if !state.entries.is_empty() {
                return Ok(self
                    .dequeue(state)
                    .map_or(Popped::End, |(epoch, item)| Popped::Item(epoch, item)));
            }
            match &state.closed {
                Some(Closed::Ended) => return Ok(Popped::End),
                Some(Closed::Failed(error)) => return Err(error.clone()),
                None => {}
            }
            if state.interrupted {
                state.interrupted = false;
                return Ok(Popped::Interrupted);
            }
            if !waited {
                waited = true;
                self.counters.consumer_waits.fetch_add(1, Ordering::Relaxed);
            }
            let Some(timeout) = timeout else {
                state = self
                    .not_empty
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            let (woken, result) = self
                .not_empty
                .wait_timeout(state, timeout)
                .unwrap_or_else(PoisonError::into_inner);
            state = woken;
            if result.timed_out() && state.entries.is_empty() && state.closed.is_none() {
                return Ok(Popped::Interrupted);
            }
        }
    }

    /// Polls for the next item; see [`BoundedQueue::pop_blocking`].
    ///
    /// # Errors
    ///
    /// * If the queue was closed with an error
    pub fn poll_pop(&self, cx: &Context<'_>) -> Poll<Result<Option<(Epoch, Item)>>> {
        let mut state = self.lock();
        if !state.entries.is_empty() {
            return Poll::Ready(Ok(self.dequeue(state)));
        }
        match &state.closed {
            Some(Closed::Ended) => return Poll::Ready(Ok(None)),
            Some(Closed::Failed(error)) => return Poll::Ready(Err(error.clone())),
            None => {}
        }
        self.counters.consumer_waits.fetch_add(1, Ordering::Relaxed);
        register(&mut state.consumer_wakers, cx.waker());
        Poll::Pending
    }

    /// Makes a consumer blocked in [`BoundedQueue::pop_interruptible`] return
    /// [`Popped::Interrupted`] (once), so its runner can handle a command.
    pub fn interrupt_consumer(&self) {
        let mut state = self.lock();
        state.interrupted = true;
        drop(state);
        self.not_empty.notify_all();
    }

    /// Drops every entry from an epoch older than `epoch` and discards later pushes from older
    /// epochs, except format events and retractions. Wakes a producer waiting for room.
    pub fn flush_before(&self, epoch: Epoch) {
        let mut state = self.lock();
        if epoch > state.min_epoch {
            state.min_epoch = epoch;
        }
        let before = state.entries.len();
        let min = state.min_epoch;
        state
            .entries
            .retain(|entry| entry.epoch >= min || outlives_flush(&entry.item));
        let flushed = (before - state.entries.len()) as u64;
        state.cost = state.entries.iter().map(|entry| entry.cost).sum();
        self.counters
            .flushed_items
            .fetch_add(flushed, Ordering::Relaxed);
        self.counters.len.store(state.cost, Ordering::Relaxed);
        let mut wakers = std::mem::take(&mut state.producer_wakers);
        drop(state);
        self.not_full.notify_all();
        wake_all(&mut wakers);
    }

    /// Ends the queue normally: the consumer drains what is left, then sees the end.
    pub fn close(&self) {
        self.close_with(Closed::Ended, true);
    }

    /// Ends the queue with an error: both ends see it (the consumer after draining
    /// nothing further; pending entries are discarded).
    pub fn fail(&self, error: PipelineError) {
        self.close_with(Closed::Failed(error), false);
    }

    /// Ends the queue with an error, which the consumer sees after draining what is left.
    pub(crate) fn break_off(&self, error: PipelineError) {
        self.close_with(Closed::Failed(error), true);
    }

    fn close_with(&self, closed: Closed, keep: bool) {
        let mut state = self.lock();
        if state.closed.is_some() {
            return;
        }
        if !keep {
            state.entries.clear();
            state.cost = 0;
            self.counters.len.store(0, Ordering::Relaxed);
        }
        state.closed = Some(closed);
        let mut wakers = std::mem::take(&mut state.consumer_wakers);
        wakers.append(&mut state.producer_wakers);
        drop(state);
        self.not_empty.notify_all();
        self.not_full.notify_all();
        wake_all(&mut wakers);
    }

    /// Whether the queue was closed or failed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.lock().closed.is_some()
    }

    /// The queue's counters and levels.
    #[must_use]
    pub fn stats(&self) -> QueueStats {
        QueueStats {
            unit: self.unit,
            capacity: self.capacity(),
            len: self.counters.len.load(Ordering::Relaxed),
            high_watermark: self.counters.high_watermark.load(Ordering::Relaxed),
            pushes: self.counters.pushes.load(Ordering::Relaxed),
            pops: self.counters.pops.load(Ordering::Relaxed),
            producer_waits: self.counters.producer_waits.load(Ordering::Relaxed),
            consumer_waits: self.counters.consumer_waits.load(Ordering::Relaxed),
            flushed_items: self.counters.flushed_items.load(Ordering::Relaxed),
            dropped_items: self.counters.dropped_items.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU32;

    use bytes::Bytes;
    use moosicbox_audio_pipeline_models::{ByteFormat, Format};

    use super::*;
    use crate::item::{ByteChunk, FormatInfo};

    fn chunk(len: usize) -> Item {
        Item::Data(Data::Bytes(ByteChunk {
            data: Bytes::from(vec![0; len]),
            offset: 0,
            epoch: Epoch::INITIAL,
        }))
    }

    fn format() -> Item {
        Item::Event(StreamEvent::Format(FormatInfo::new(Format::Bytes(
            ByteFormat::default(),
        ))))
    }

    fn noop_cx() -> Context<'static> {
        Context::from_waker(Waker::noop())
    }

    #[test]
    fn capacity_counts_cost_not_items() {
        let queue = BoundedQueue::new(QueueId(0), CostUnit::Bytes, 10);
        queue.push_now(Epoch(0), chunk(6)).unwrap();
        assert!(queue.poll_reserve(&noop_cx()).is_ready());
        queue.push_now(Epoch(0), chunk(6)).unwrap();
        assert!(queue.poll_reserve(&noop_cx()).is_pending());
        queue.push_now(Epoch(0), format()).unwrap(); // events are free
        assert_eq!(queue.stats().len, 12);
        assert_eq!(queue.stats().high_watermark, 12);
        assert_eq!(queue.stats().producer_waits, 1);
    }

    #[test]
    fn oversized_items_are_accepted_into_an_empty_queue() {
        let queue = BoundedQueue::new(QueueId(0), CostUnit::Bytes, 4);
        queue.push_blocking(Epoch(0), chunk(100)).unwrap();
        assert_eq!(queue.stats().len, 100);
    }

    #[test]
    fn flush_drops_older_epochs_but_keeps_formats() {
        let queue = BoundedQueue::new(QueueId(0), CostUnit::Bytes, 1000);
        queue.push_now(Epoch(0), format()).unwrap();
        queue.push_now(Epoch(0), chunk(5)).unwrap();
        queue.push_now(Epoch(1), chunk(7)).unwrap();
        queue.flush_before(Epoch(1));
        queue.push_now(Epoch(0), chunk(9)).unwrap(); // stale push: discarded
        let mut seen = vec![];
        while let Poll::Ready(Ok(Some((epoch, item)))) = queue.poll_pop(&noop_cx()) {
            seen.push((epoch, cost_of(&item), matches!(item, Item::Event(_))));
            if seen.len() > 10 {
                break;
            }
            if queue.stats().len == 0 && queue.poll_pop(&noop_cx()).is_pending() {
                break;
            }
        }
        assert_eq!(seen, [(Epoch(0), 0, true), (Epoch(1), 7, false)]);
        assert_eq!(queue.stats().flushed_items, 2);
    }

    #[test]
    fn a_format_from_before_a_flush_still_arrives() {
        let queue = BoundedQueue::new(QueueId(0), CostUnit::Bytes, 1000);
        // The seek flushes the queue while the producer is about to push its format, which
        // it will not announce again.
        queue.flush_before(Epoch(1));
        queue.push_blocking(Epoch(0), format()).unwrap();
        queue.push_blocking(Epoch(0), chunk(5)).unwrap();
        queue.push_blocking(Epoch(1), chunk(7)).unwrap();
        queue.close();
        let mut seen = vec![];
        while let Some((epoch, item)) = queue.pop_blocking().unwrap() {
            seen.push((epoch, cost_of(&item), matches!(item, Item::Event(_))));
        }
        assert_eq!(seen, [(Epoch(0), 0, true), (Epoch(1), 7, false)]);
        assert_eq!(queue.stats().flushed_items, 1);
    }

    #[test]
    fn close_lets_the_consumer_drain_then_end() {
        let queue = BoundedQueue::new(QueueId(0), CostUnit::Bytes, 100);
        queue.push_now(Epoch(0), chunk(1)).unwrap();
        queue.close();
        assert!(queue.push_now(Epoch(0), chunk(1)).is_err());
        assert!(matches!(queue.pop_blocking(), Ok(Some(_))));
        assert!(matches!(queue.pop_blocking(), Ok(None)));
    }

    #[test]
    fn fail_discards_pending_items_and_reports_the_error() {
        let queue = BoundedQueue::new(QueueId(0), CostUnit::Bytes, 100);
        queue.push_now(Epoch(0), chunk(1)).unwrap();
        queue.fail(PipelineError::cancelled());
        assert!(queue.pop_blocking().unwrap_err().is_cancelled());
        assert!(
            queue
                .push_blocking(Epoch(0), chunk(1))
                .unwrap_err()
                .is_cancelled()
        );
    }

    #[test]
    fn frames_are_the_unit_for_audio() {
        let spec = moosicbox_audio_pipeline_models::StreamSpec::new(
            48_000,
            moosicbox_audio_pipeline_models::ChannelLayout::Stereo,
            moosicbox_audio_pipeline_models::SampleFormat::F32,
        );
        let block = crate::buffer::AudioBlock::from_planes(
            spec,
            &[vec![0.0; 480], vec![0.0; 480]],
            moosicbox_audio_pipeline_models::MediaPos::zero(NonZeroU32::new(48_000).unwrap()),
        );
        let queue = BoundedQueue::new(QueueId(0), unit_for(PortKind::Pcm), 960);
        queue
            .push_now(Epoch(0), Item::Data(Data::Pcm(block)))
            .unwrap();
        assert_eq!(queue.stats().len, 480);
        assert_eq!(queue.stats().unit, CostUnit::Frames);
    }
}
