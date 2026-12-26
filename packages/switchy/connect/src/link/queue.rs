//! A small multi-producer, multi-consumer queue that wakes its consumers
//! through [`Notify`] (so it behaves the same on every `switchy_async`
//! backend) and can be closed.

use std::collections::VecDeque;
use switchy_thread::sync::Mutex;

use switchy_async::sync::Notify;

struct State<T> {
    items: VecDeque<T>,
    closed: bool,
}

/// The queue.
pub struct Queue<T> {
    state: Mutex<State<T>>,
    notify: Notify,
    /// The most items it holds; past it the oldest are dropped.
    capacity: Option<usize>,
}

impl<T> Queue<T> {
    /// An empty queue holding at most `capacity` items (unbounded for `None`).
    // `Notify::new` is const on the simulator only, not on Tokio.
    #[allow(clippy::missing_const_for_fn)]
    pub fn new(capacity: Option<usize>) -> Self {
        Self {
            state: Mutex::new(State {
                items: VecDeque::new(),
                closed: false,
            }),
            notify: Notify::new(),
            capacity,
        }
    }

    fn state(&self) -> switchy_thread::sync::MutexGuard<'_, State<T>> {
        self.state
            .lock()
            .unwrap_or_else(switchy_thread::sync::PoisonError::into_inner)
    }

    /// Add `item`; `false` (and `item` dropped) once the queue is closed.
    pub fn push(&self, item: T) -> bool {
        {
            let mut state = self.state();
            if state.closed {
                return false;
            }
            state.items.push_back(item);
            if let Some(capacity) = self.capacity {
                while state.items.len() > capacity {
                    state.items.pop_front();
                }
            }
            drop(state);
        }
        self.notify.notify_one();
        true
    }

    /// Add `item` unless the queue already holds `limit` items: then (or once
    /// it is closed) `item` comes back.
    ///
    /// # Errors
    ///
    /// * `item` itself, when the queue is full or closed
    pub fn try_push(&self, item: T, limit: usize) -> Result<(), T> {
        {
            let mut state = self.state();
            if state.closed || state.items.len() >= limit {
                return Err(item);
            }
            state.items.push_back(item);
            drop(state);
        }
        self.notify.notify_one();
        Ok(())
    }

    /// How many items it holds.
    pub fn len(&self) -> usize {
        self.state().items.len()
    }

    /// Whether it is closed.
    pub fn is_closed(&self) -> bool {
        self.state().closed
    }

    /// Close it: consumers get what is left, then `None`.
    pub fn close(&self) {
        self.state().closed = true;
        self.notify.notify_waiters();
        self.notify.notify_one();
    }

    /// The next item, waiting for one; `None` once closed and empty.
    pub async fn pop(&self) -> Option<T> {
        loop {
            {
                let mut state = self.state();
                if let Some(item) = state.items.pop_front() {
                    let more = !state.items.is_empty();
                    drop(state);
                    if more {
                        self.notify.notify_one();
                    }
                    return Some(item);
                }
                if state.closed {
                    drop(state);
                    // Pass the wake on to the next waiting consumer.
                    self.notify.notify_one();
                    return None;
                }
            }
            self.notify.notified().await;
        }
    }
}
