//! Bounded, epoch-aware queues: the only hand-off between segments.
//!
//! Capacity counts packets or frames (events are free), so memory is bounded by the number
//! of pictures in flight. Each entry carries the epoch it was produced in: a flush drops
//! entries from older epochs and refuses later pushes from them, so a seek takes effect at
//! once instead of after the old data has drained. Format events survive both, so the
//! consumer always knows the format of what follows.

use std::collections::VecDeque;

use moosicbox_audio_pipeline_models::{Epoch, QueueId};
use switchy_thread::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use crate::{
    error::{ErrorKind, PipelineError, Result},
    item::{Item, StreamEvent},
};

/// How a queue ended.
#[derive(Debug, Clone)]
enum Closed {
    /// Nothing more follows.
    Ended,
    /// The pipeline failed or was stopped.
    Failed(PipelineError),
}

impl Closed {
    fn error(&self) -> PipelineError {
        match self {
            Self::Ended => PipelineError::new(ErrorKind::Closed, "the queue has ended"),
            Self::Failed(error) => error.clone(),
        }
    }
}

struct State {
    entries: VecDeque<(Epoch, Item)>,
    /// How many entries are data.
    len: usize,
    min_epoch: Epoch,
    closed: Option<Closed>,
    stats: QueueStats,
}

/// Counters and levels for one queue.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueueStats {
    /// The most packets or frames it holds.
    pub capacity: usize,
    /// Packets or frames it holds now.
    pub len: usize,
    /// The most it ever held.
    pub high_watermark: usize,
    /// Packets or frames pushed.
    pub pushes: u64,
    /// Packets or frames popped.
    pub pops: u64,
    /// Times the producer waited because the queue was full.
    pub producer_waits: u64,
    /// Times the consumer waited because the queue was empty.
    pub consumer_waits: u64,
    /// Packets or frames discarded because a seek made them stale.
    pub flushed: u64,
    /// Packets or frames dropped to make room (lossy tee outputs).
    pub dropped: u64,
}

/// A bounded queue of items between two segments.
pub struct BoundedQueue {
    id: QueueId,
    capacity: usize,
    state: Mutex<State>,
    not_full: Condvar,
    not_empty: Condvar,
}

impl std::fmt::Debug for BoundedQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BoundedQueue")
            .field("id", &self.id)
            .field("capacity", &self.capacity)
            .finish_non_exhaustive()
    }
}

impl BoundedQueue {
    /// An empty queue holding up to `capacity` packets or frames (at least one).
    #[must_use]
    pub fn new(id: QueueId, capacity: usize) -> Self {
        let capacity = capacity.max(1);
        Self {
            id,
            capacity,
            state: Mutex::new(State {
                entries: VecDeque::new(),
                len: 0,
                min_epoch: Epoch::INITIAL,
                closed: None,
                stats: QueueStats {
                    capacity,
                    ..QueueStats::default()
                },
            }),
            not_full: Condvar::new(),
            not_empty: Condvar::new(),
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

    /// Pushes `item` produced in `epoch`, blocking while the queue is full. Items from an
    /// epoch older than the last flush are discarded without waiting.
    ///
    /// # Errors
    ///
    /// * The error the queue was failed with, or [`ErrorKind::Closed`] if it has ended
    // The guard moves into `enqueue`, which releases it before waking the consumer.
    #[allow(clippy::significant_drop_tightening)]
    pub fn push(&self, epoch: Epoch, item: Item) -> Result<()> {
        let mut state = self.lock();
        let mut waited = false;
        loop {
            if let Some(closed) = &state.closed {
                return Err(closed.error());
            }
            let is_data = matches!(item, Item::Data(_));
            if !is_data || epoch < state.min_epoch || state.len < self.capacity {
                break;
            }
            if !waited {
                waited = true;
                state.stats.producer_waits += 1;
            }
            state = self
                .not_full
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        self.enqueue(state, epoch, item);
        Ok(())
    }

    /// Pushes without waiting: when the queue is full, the oldest data is dropped (events
    /// are kept) to make room. For lossy consumers that must never slow the producer.
    ///
    /// # Errors
    ///
    /// * The error the queue was failed with, or [`ErrorKind::Closed`] if it has ended
    #[allow(clippy::significant_drop_tightening)] // as in `push`
    pub fn push_dropping_oldest(&self, epoch: Epoch, item: Item) -> Result<()> {
        let mut state = self.lock();
        if let Some(closed) = &state.closed {
            return Err(closed.error());
        }
        if matches!(item, Item::Data(_))
            && epoch >= state.min_epoch
            && state.len >= self.capacity
            && let Some(index) = state
                .entries
                .iter()
                .position(|(_, item)| matches!(item, Item::Data(_)))
        {
            state.entries.remove(index);
            state.len -= 1;
            state.stats.dropped += 1;
        }
        self.enqueue(state, epoch, item);
        Ok(())
    }

    fn enqueue(&self, mut state: MutexGuard<'_, State>, epoch: Epoch, item: Item) {
        let is_data = matches!(item, Item::Data(_));
        let is_format = matches!(item, Item::Event(StreamEvent::Format(_)));
        if epoch < state.min_epoch && !is_format {
            state.stats.flushed += u64::from(is_data);
            return;
        }
        state.entries.push_back((epoch, item));
        if is_data {
            state.len += 1;
            state.stats.pushes += 1;
            state.stats.high_watermark = state.stats.high_watermark.max(state.len);
        }
        drop(state);
        self.not_empty.notify_one();
    }

    /// Pops the next item and its epoch, blocking while the queue is empty. `Ok(None)` once
    /// the queue has ended and everything was consumed.
    ///
    /// # Errors
    ///
    /// * The error the queue was failed with
    pub fn pop(&self) -> Result<Option<(Epoch, Item)>> {
        let mut state = self.lock();
        let mut waited = false;
        loop {
            if let Some(entry) = state.entries.pop_front() {
                if matches!(entry.1, Item::Data(_)) {
                    state.len -= 1;
                    state.stats.pops += 1;
                }
                drop(state);
                self.not_full.notify_one();
                return Ok(Some(entry));
            }
            match &state.closed {
                Some(Closed::Ended) => return Ok(None),
                Some(Closed::Failed(error)) => return Err(error.clone()),
                None => {}
            }
            if !waited {
                waited = true;
                state.stats.consumer_waits += 1;
            }
            state = self
                .not_empty
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Drops everything from an epoch older than `epoch` and discards later pushes from
    /// older epochs, except the format in force. Wakes a producer waiting for room.
    pub fn flush_before(&self, epoch: Epoch) {
        let mut state = self.lock();
        if epoch <= state.min_epoch {
            return;
        }
        state.min_epoch = epoch;
        let mut kept = VecDeque::new();
        let mut format = None;
        let before = state.len;
        for (entry_epoch, item) in std::mem::take(&mut state.entries) {
            if entry_epoch >= epoch {
                kept.push_back((entry_epoch, item));
            } else if matches!(item, Item::Event(StreamEvent::Format(_))) {
                format = Some((entry_epoch, item));
            }
        }
        // Older epochs come first in the queue, so the format goes before what is kept.
        if let Some(format) = format {
            kept.push_front(format);
        }
        state.len = kept
            .iter()
            .filter(|(_, item)| matches!(item, Item::Data(_)))
            .count();
        state.stats.flushed += (before - state.len) as u64;
        state.entries = kept;
        drop(state);
        self.not_full.notify_all();
    }

    /// The oldest epoch the queue still takes data from.
    #[must_use]
    pub fn min_epoch(&self) -> Epoch {
        self.lock().min_epoch
    }

    /// Ends the queue: the consumer drains what is left, then sees the end.
    pub fn close(&self) {
        self.close_with(Closed::Ended, None);
    }

    /// Adds an end of stream in the newest epoch, then ends the queue. Never waits.
    pub fn finish(&self) {
        self.close_with(Closed::Ended, Some(StreamEvent::EndOfStream));
    }

    /// Ends the queue with an error both ends see at once: what is queued is discarded.
    pub fn fail(&self, error: PipelineError) {
        self.close_with(Closed::Failed(error), None);
    }

    fn close_with(&self, closed: Closed, last: Option<StreamEvent>) {
        let mut state = self.lock();
        if state.closed.is_some() {
            return;
        }
        if let Some(event) = last {
            let epoch = state
                .entries
                .back()
                .map_or(state.min_epoch, |(epoch, _)| (*epoch).max(state.min_epoch));
            state.entries.push_back((epoch, Item::Event(event)));
        }
        if matches!(closed, Closed::Failed(_)) {
            state.entries.clear();
            state.len = 0;
        }
        state.closed = Some(closed);
        drop(state);
        self.not_empty.notify_all();
        self.not_full.notify_all();
    }

    /// The queue's counters and levels.
    #[must_use]
    pub fn stats(&self) -> QueueStats {
        let state = self.lock();
        QueueStats {
            len: state.len,
            ..state.stats
        }
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_video_pipeline_models::{
        FrameSpec, PixelFormat, Rational, Timestamp, VideoCodec, VideoStreamSpec,
    };
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::{
        item::{Data, Format},
        packet::EncodedVideoPacket,
    };

    fn packet(ticks: i64) -> Item {
        let pts = Timestamp::new(ticks, Rational::MILLISECONDS);
        Item::Data(Data::Packet(EncodedVideoPacket::new(vec![0; 10], pts)))
    }

    fn format(width: u32) -> Item {
        let frame = FrameSpec::new(PixelFormat::Yuv420p, width, 16).unwrap();
        let stream = VideoStreamSpec::new(VideoCodec::H264, frame, Rational::MILLISECONDS);
        Item::Event(StreamEvent::Format(stream.into()))
    }

    /// What is left in `queue`: `p<ticks>`, `f<width>`, or `eos`, each with its epoch.
    fn drain(queue: &BoundedQueue) -> Vec<(u64, String)> {
        std::iter::from_fn(|| queue.pop().unwrap())
            .map(|(epoch, item)| {
                let name = match item {
                    Item::Data(data) => format!("p{}", data.pts().ticks()),
                    Item::Event(StreamEvent::Format(Format::Packets(stream))) => {
                        format!("f{}", stream.frame.width)
                    }
                    Item::Event(StreamEvent::EndOfStream) => "eos".to_string(),
                    Item::Event(event) => format!("{event:?}"),
                };
                (epoch.0, name)
            })
            .collect()
    }

    fn named(items: &[(u64, &str)]) -> Vec<(u64, String)> {
        items.iter().map(|(e, n)| (*e, (*n).to_string())).collect()
    }

    #[test]
    fn a_flush_drops_older_epochs_but_keeps_the_format_in_force() {
        let queue = BoundedQueue::new(QueueId(0), 8);
        queue.push(Epoch(0), format(16)).unwrap();
        queue.push(Epoch(0), packet(1)).unwrap();
        queue.push(Epoch(0), format(32)).unwrap();
        queue.push(Epoch(0), packet(2)).unwrap();
        queue.flush_before(Epoch(1));
        // Stragglers from before the seek: data and ends are discarded, formats are not.
        queue.push(Epoch(0), packet(3)).unwrap();
        queue.push(Epoch(0), format(64)).unwrap();
        queue
            .push(Epoch(0), Item::Event(StreamEvent::EndOfStream))
            .unwrap();
        queue.push(Epoch(1), packet(4)).unwrap();
        assert_eq!((queue.stats().flushed, queue.stats().len), (3, 1));
        queue.finish();
        assert_eq!(
            drain(&queue),
            named(&[(0, "f32"), (0, "f64"), (1, "p4"), (1, "eos")])
        );
    }

    #[test]
    fn a_lossy_push_drops_the_oldest_data_only() {
        let queue = BoundedQueue::new(QueueId(0), 2);
        queue.push(Epoch(0), format(16)).unwrap();
        for ticks in 0..5 {
            queue.push_dropping_oldest(Epoch(0), packet(ticks)).unwrap();
        }
        queue.close();
        assert_eq!(drain(&queue), named(&[(0, "f16"), (0, "p3"), (0, "p4")]));
        let stats = queue.stats();
        assert_eq!((stats.dropped, stats.high_watermark, stats.pops), (3, 2, 2));
    }

    #[test]
    fn stale_pushes_never_wait_and_events_need_no_room() {
        let queue = BoundedQueue::new(QueueId(0), 1);
        queue.flush_before(Epoch(1));
        queue.push(Epoch(1), packet(0)).unwrap();
        queue.push(Epoch(0), packet(1)).unwrap();
        queue
            .push(Epoch(1), Item::Event(StreamEvent::EndOfStream))
            .unwrap();
        assert_eq!(queue.stats().producer_waits, 0);
    }

    #[test]
    fn a_failure_discards_what_is_queued_and_reaches_both_ends() {
        let queue = BoundedQueue::new(QueueId(0), 4);
        queue.push(Epoch(0), packet(0)).unwrap();
        queue.fail(PipelineError::new(ErrorKind::Decode, "corrupt"));
        queue.close();
        assert_eq!(queue.pop().unwrap_err().kind, ErrorKind::Decode);
        assert_eq!(
            queue.push(Epoch(0), packet(1)).unwrap_err().kind,
            ErrorKind::Decode
        );
    }

    #[test]
    fn pushing_after_the_end_is_an_error() {
        let queue = BoundedQueue::new(QueueId(0), 4);
        queue.finish();
        assert_eq!(
            queue.push(Epoch(0), packet(0)).unwrap_err().kind,
            ErrorKind::Closed
        );
        assert_eq!(drain(&queue), named(&[(0, "eos")]));
    }
}
