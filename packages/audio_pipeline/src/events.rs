//! A lossy broadcast of [`PipelineEvent`]s.
//!
//! Events go into one bounded ring; each subscriber keeps a cursor into it. Publishing
//! never waits for subscribers: a subscriber that falls more than the ring's capacity
//! behind receives a [`PipelineEvent::Lagged`] record with the number it missed, then
//! continues from the oldest retained event.

use std::{
    collections::VecDeque,
    task::{Context, Poll, Waker},
    time::Instant,
};

use moosicbox_audio_pipeline_models::{EventRecord, PipelineEvent};
use switchy_thread::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use crate::sync::{register, wake_all};

/// Events retained for subscribers by default.
pub const DEFAULT_EVENT_CAPACITY: usize = 1024;

struct State {
    records: VecDeque<EventRecord>,
    next_seq: u64,
    closed: bool,
    wakers: Vec<Waker>,
}

/// The pipeline's event ring.
pub struct EventBus {
    state: Mutex<State>,
    published: Condvar,
    capacity: usize,
    started: Instant,
}

impl std::fmt::Debug for EventBus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventBus")
            .field("capacity", &self.capacity)
            .finish_non_exhaustive()
    }
}

impl EventBus {
    /// A bus retaining the last `capacity` events (at least 1).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            state: Mutex::new(State {
                records: VecDeque::new(),
                next_seq: 0,
                closed: false,
                wakers: vec![],
            }),
            published: Condvar::new(),
            capacity: capacity.max(1),
            started: switchy_time::instant_now(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Publishes `event` to every subscriber.
    pub fn publish(&self, event: PipelineEvent) {
        let at_micros = u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX);
        let mut state = self.lock();
        let seq = state.next_seq;
        state.next_seq += 1;
        state.records.push_back(EventRecord {
            seq,
            at_micros,
            event,
        });
        if state.records.len() > self.capacity {
            state.records.pop_front();
        }
        let mut wakers = std::mem::take(&mut state.wakers);
        drop(state);
        self.published.notify_all();
        wake_all(&mut wakers);
    }

    /// Ends the stream: subscribers drain what is left, then see the end.
    pub fn close(&self) {
        let mut state = self.lock();
        state.closed = true;
        let mut wakers = std::mem::take(&mut state.wakers);
        drop(state);
        self.published.notify_all();
        wake_all(&mut wakers);
    }

    /// A subscriber receiving events published from now on.
    #[must_use]
    pub fn subscribe(self: &Arc<Self>) -> EventStream {
        let next = self.lock().next_seq;
        EventStream {
            bus: Arc::clone(self),
            next,
        }
    }

    /// A subscriber receiving every event still retained, then new ones.
    #[must_use]
    pub fn subscribe_from_start(self: &Arc<Self>) -> EventStream {
        let next = self.lock().records.front().map_or(0, |record| record.seq);
        EventStream {
            bus: Arc::clone(self),
            next,
        }
    }
}

/// One subscriber's view of a pipeline's events.
pub struct EventStream {
    bus: Arc<EventBus>,
    next: u64,
}

/// What reading the stream produced.
enum Read {
    Record(EventRecord),
    Empty,
    Ended,
}

impl EventStream {
    fn read(&mut self, state: &State) -> Read {
        if let Some(oldest) = state.records.front() {
            if self.next < oldest.seq {
                let missed = oldest.seq - self.next;
                let at_micros = oldest.at_micros;
                self.next = oldest.seq;
                return Read::Record(EventRecord {
                    seq: oldest.seq,
                    at_micros,
                    event: PipelineEvent::Lagged { missed },
                });
            }
            let index = usize::try_from(self.next - oldest.seq).unwrap_or(usize::MAX);
            if let Some(record) = state.records.get(index) {
                self.next += 1;
                return Read::Record(record.clone());
            }
        }
        if state.closed {
            Read::Ended
        } else {
            Read::Empty
        }
    }

    /// The next event if one is ready, without waiting.
    pub fn try_next(&mut self) -> Option<EventRecord> {
        let bus = Arc::clone(&self.bus);
        let state = bus.lock();
        match self.read(&state) {
            Read::Record(record) => Some(record),
            Read::Empty | Read::Ended => None,
        }
    }

    /// Blocks for the next event; `None` once the pipeline is gone and every event was read.
    pub fn next_blocking(&mut self) -> Option<EventRecord> {
        let bus = Arc::clone(&self.bus);
        let mut state = bus.lock();
        loop {
            match self.read(&state) {
                Read::Record(record) => return Some(record),
                Read::Ended => return None,
                Read::Empty => {
                    state = bus
                        .published
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
        }
    }

    /// Polls for the next event; see [`EventStream::next_blocking`].
    pub fn poll_next(&mut self, cx: &Context<'_>) -> Poll<Option<EventRecord>> {
        let bus = Arc::clone(&self.bus);
        let mut state = bus.lock();
        match self.read(&state) {
            Read::Record(record) => Poll::Ready(Some(record)),
            Read::Ended => Poll::Ready(None),
            Read::Empty => {
                register(&mut state.wakers, cx.waker());
                Poll::Pending
            }
        }
    }

    /// The next event; `None` once the pipeline is gone and every event was read.
    pub async fn next(&mut self) -> Option<EventRecord> {
        std::future::poll_fn(|cx| self.poll_next(cx)).await
    }
}

#[cfg(test)]
mod tests {
    use moosicbox_audio_pipeline_models::PipelineState;

    use super::*;

    fn state_changed() -> PipelineEvent {
        PipelineEvent::StateChanged {
            from: PipelineState::Ready,
            to: PipelineState::Running,
        }
    }

    #[test]
    fn subscribers_see_events_in_order_with_sequence_numbers() {
        let bus = Arc::new(EventBus::new(8));
        let mut events = bus.subscribe();
        bus.publish(state_changed());
        bus.publish(PipelineEvent::EndOfStream);
        let first = events.try_next().unwrap();
        let second = events.try_next().unwrap();
        assert_eq!((first.seq, second.seq), (0, 1));
        assert_eq!(second.event, PipelineEvent::EndOfStream);
        assert!(events.try_next().is_none());
    }

    #[test]
    fn lagging_subscribers_are_told_how_much_they_missed() {
        let bus = Arc::new(EventBus::new(2));
        let mut events = bus.subscribe();
        for _ in 0..5 {
            bus.publish(state_changed());
        }
        assert_eq!(
            events.try_next().unwrap().event,
            PipelineEvent::Lagged { missed: 3 }
        );
        assert_eq!(events.try_next().unwrap().seq, 3);
        assert_eq!(events.try_next().unwrap().seq, 4);
        assert!(events.try_next().is_none());
    }

    #[test]
    fn closed_bus_ends_after_draining() {
        let bus = Arc::new(EventBus::new(4));
        let mut events = bus.subscribe();
        bus.publish(PipelineEvent::EndOfStream);
        bus.close();
        assert!(events.next_blocking().is_some());
        assert!(events.next_blocking().is_none());
    }
}
