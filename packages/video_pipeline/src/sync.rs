//! Small synchronization helpers that work for blocking threads and async tasks alike.
//!
//! Everything here uses `switchy_thread::sync`, so under the simulator every wait and wake
//! is a deterministic switch point.

use std::{
    collections::VecDeque,
    future::Future,
    pin::Pin,
    task::{Context, Poll, Waker},
};

use switchy_thread::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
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
    /// Sets the value, unless it is set already.
    pub fn set(&self, value: T) {
        let mut state = lock(&self.state);
        if state.value.is_some() {
            return;
        }
        state.value = Some(value);
        let wakers = std::mem::take(&mut state.wakers);
        drop(state);
        self.set.notify_all();
        for waker in wakers {
            waker.wake();
        }
    }

    /// The value, if set.
    pub fn get(&self) -> Option<T> {
        lock(&self.state).value.clone()
    }

    /// Blocks until the value is set.
    pub fn wait(&self) -> T {
        let mut state = lock(&self.state);
        loop {
            if let Some(value) = &state.value {
                return value.clone();
            }
            state = self.set.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// A future resolving to the value.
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
        let mut state = lock(&self.cell.state);
        if let Some(value) = &state.value {
            return Poll::Ready(value.clone());
        }
        if !state.wakers.iter().any(|w| w.will_wake(cx.waker())) {
            state.wakers.push(cx.waker().clone());
        }
        drop(state);
        Poll::Pending
    }
}

/// A queue of commands for one segment, waited on by its runner.
pub struct Inbox<C> {
    state: Mutex<InboxState<C>>,
    ready: Condvar,
}

struct InboxState<C> {
    commands: VecDeque<C>,
    kicked: bool,
    /// The runner is gone: nothing would handle another command.
    closed: bool,
}

impl<C> Default for Inbox<C> {
    fn default() -> Self {
        Self {
            state: Mutex::new(InboxState {
                commands: VecDeque::new(),
                kicked: false,
                closed: false,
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
        drop(state);
        self.ready.notify_all();
        Ok(())
    }

    /// Takes the commands left and accepts no more, in one step: every command is either
    /// among them or handed back to its sender.
    pub fn close(&self) -> VecDeque<C> {
        let mut state = lock(&self.state);
        state.closed = true;
        std::mem::take(&mut state.commands)
    }

    /// Wakes the runner without a command, so it checks again whether to go on.
    pub fn kick(&self) {
        lock(&self.state).kicked = true;
        self.ready.notify_all();
    }

    /// Takes every queued command.
    pub fn drain(&self) -> VecDeque<C> {
        std::mem::take(&mut lock(&self.state).commands)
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
        state.kicked = false;
        drop(state);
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
        assert!(inbox.drain().is_empty());
    }

    #[test]
    fn a_cell_keeps_its_first_value_and_wakes_tasks() {
        let cell = Arc::new(Cell::default());
        let mut future = std::pin::pin!(cell.wait_async());
        let mut cx = Context::from_waker(Waker::noop());
        assert!(future.as_mut().poll(&mut cx).is_pending());
        cell.set(1);
        cell.set(2);
        assert_eq!(future.as_mut().poll(&mut cx), Poll::Ready(1));
        assert_eq!((cell.get(), cell.wait()), (Some(1), 1));
    }
}
