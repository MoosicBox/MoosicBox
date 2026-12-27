//! Small synchronization helpers that work for blocking threads and async tasks alike.
//!
//! Everything here uses `switchy_thread::sync`, so under the simulator every wait and
//! wake is a deterministic switch point.

use std::{
    collections::VecDeque,
    future::Future,
    pin::Pin,
    task::{Context, Poll, Waker},
    time::Duration,
};

use switchy_thread::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Wakes every waker in `wakers`, emptying it.
pub fn wake_all(wakers: &mut Vec<Waker>) {
    for waker in wakers.drain(..) {
        waker.wake();
    }
}

/// Registers `waker` unless an equivalent one is already registered.
pub fn register(wakers: &mut Vec<Waker>, waker: &Waker) {
    if !wakers.iter().any(|w| w.will_wake(waker)) {
        wakers.push(waker.clone());
    }
}

/// A value set once, awaited by any number of blocking or async waiters.
pub struct Cell<T: Clone> {
    state: Mutex<CellState<T>>,
    set: Condvar,
}

struct CellState<T> {
    value: Option<T>,
    wakers: Vec<Waker>,
}

impl<T: Clone> Default for Cell<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(CellState {
                value: None,
                wakers: vec![],
            }),
            set: Condvar::new(),
        }
    }
}

impl<T: Clone> Cell<T> {
    /// Sets the value if it is not set yet; returns whether it was set by this call.
    pub fn set(&self, value: T) -> bool {
        let mut state = lock(&self.state);
        if state.value.is_some() {
            return false;
        }
        state.value = Some(value);
        let mut wakers = std::mem::take(&mut state.wakers);
        drop(state);
        self.set.notify_all();
        wake_all(&mut wakers);
        true
    }

    /// Replaces the value (or clears it with `None`), waking waiters if one is set.
    pub fn replace(&self, value: Option<T>) {
        let mut state = lock(&self.state);
        let notify = value.is_some();
        state.value = value;
        let mut wakers = if notify {
            std::mem::take(&mut state.wakers)
        } else {
            vec![]
        };
        drop(state);
        if notify {
            self.set.notify_all();
            wake_all(&mut wakers);
        }
    }

    /// The value, if set.
    #[must_use]
    pub fn get(&self) -> Option<T> {
        lock(&self.state).value.clone()
    }

    /// Blocks until the value is set.
    #[must_use]
    pub fn wait(&self) -> T {
        let mut state = lock(&self.state);
        loop {
            if let Some(value) = &state.value {
                return value.clone();
            }
            state = self.set.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Blocks until the value is set, for at most `timeout`.
    #[must_use]
    pub fn wait_within(&self, timeout: Duration) -> Option<T> {
        self.set
            .wait_timeout_while(lock(&self.state), timeout, |state| state.value.is_none())
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .value
            .clone()
    }

    /// Polls for the value.
    pub fn poll_get(&self, cx: &Context<'_>) -> Poll<T> {
        let mut state = lock(&self.state);
        if let Some(value) = &state.value {
            return Poll::Ready(value.clone());
        }
        register(&mut state.wakers, cx.waker());
        Poll::Pending
    }

    /// A future resolving to the value.
    #[must_use]
    pub fn wait_async(self: &Arc<Self>) -> CellFuture<T> {
        CellFuture {
            cell: Arc::clone(self),
        }
    }
}

/// Resolves when a [`Cell`] is set.
pub struct CellFuture<T: Clone> {
    cell: Arc<Cell<T>>,
}

impl<T: Clone> Future for CellFuture<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<T> {
        self.cell.poll_get(cx)
    }
}

/// A queue of commands for one segment, waited on by its runner (blocking or async).
pub struct Inbox<C> {
    state: Mutex<InboxState<C>>,
    ready: Condvar,
}

struct InboxState<C> {
    commands: VecDeque<C>,
    kicked: bool,
    /// The runner is gone: nothing would handle another command.
    closed: bool,
    wakers: Vec<Waker>,
}

impl<C> Default for Inbox<C> {
    fn default() -> Self {
        Self {
            state: Mutex::new(InboxState {
                commands: VecDeque::new(),
                kicked: false,
                closed: false,
                wakers: vec![],
            }),
            ready: Condvar::new(),
        }
    }
}

impl<C> Inbox<C> {
    /// Queues a command and wakes the runner.
    ///
    /// # Errors
    ///
    /// * If the runner is gone: hands the command back
    pub fn send(&self, command: C) -> Result<(), C> {
        let mut state = lock(&self.state);
        if state.closed {
            return Err(command);
        }
        state.commands.push_back(command);
        let mut wakers = std::mem::take(&mut state.wakers);
        drop(state);
        self.ready.notify_all();
        wake_all(&mut wakers);
        Ok(())
    }

    /// Takes the commands left and accepts no more, in one step: every command is either
    /// among them or handed back to its sender.
    pub fn close(&self) -> Vec<C> {
        let mut state = lock(&self.state);
        state.closed = true;
        state.commands.drain(..).collect()
    }

    /// Wakes the runner without a command, so it re-checks shared flags.
    pub fn kick(&self) {
        let mut state = lock(&self.state);
        state.kicked = true;
        let mut wakers = std::mem::take(&mut state.wakers);
        drop(state);
        self.ready.notify_all();
        wake_all(&mut wakers);
    }

    /// Takes every queued command (and clears a pending kick).
    pub fn drain(&self) -> Vec<C> {
        let mut state = lock(&self.state);
        state.kicked = false;
        state.commands.drain(..).collect()
    }

    /// Blocks until a command or a kick arrives.
    pub fn wait(&self) {
        let mut state = lock(&self.state);
        while state.commands.is_empty() && !state.kicked {
            state = self
                .ready
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
        drop(state);
    }

    /// Polls for a command or a kick.
    pub fn poll_ready(&self, cx: &Context<'_>) -> Poll<()> {
        let mut state = lock(&self.state);
        if !state.commands.is_empty() || state.kicked {
            return Poll::Ready(());
        }
        register(&mut state.wakers, cx.waker());
        Poll::Pending
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_closed_inbox_hands_commands_back() {
        let inbox = Inbox::default();
        assert_eq!(inbox.send(1), Ok(()));
        assert_eq!(inbox.close(), [1]);
        assert_eq!(inbox.send(2), Err(2), "nobody would ever answer it");
        assert_eq!(inbox.drain(), [0; 0]);
    }
}
