//! The readiness of one registered I/O source.

use std::{
    io,
    sync::{Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Waker},
};

use crate::native::sys::Event;

const READABLE: u8 = 1;
const WRITABLE: u8 = 1 << 1;
const READ_CLOSED: u8 = 1 << 2;
const WRITE_CLOSED: u8 = 1 << 3;
const ERROR: u8 = 1 << 4;

/// Which side of a source an operation waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
    Read,
    Write,
}

impl Direction {
    const fn mask(self) -> u8 {
        match self {
            Self::Read => READABLE | READ_CLOSED | ERROR,
            Self::Write => WRITABLE | WRITE_CLOSED | ERROR,
        }
    }
}

/// Readiness observed at one tick, to clear only if nothing newer arrived.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ReadyEvent {
    tick: u64,
    ready: u8,
}

impl ReadyEvent {
    pub(crate) const fn is_read_closed(self) -> bool {
        self.ready & READ_CLOSED != 0
    }
}

#[derive(Debug, Default)]
struct State {
    ready: u8,
    tick: u64,
    reader: Option<Waker>,
    writer: Option<Waker>,
    shutdown: bool,
}

#[derive(Debug)]
pub(crate) struct ScheduledIo {
    pub(crate) token: u64,
    state: Mutex<State>,
}

impl ScheduledIo {
    pub(crate) fn new(token: u64) -> Self {
        Self {
            token,
            state: Mutex::new(State::default()),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records `event` and wakes the tasks waiting for what it made ready.
    pub(crate) fn set_ready(&self, event: &Event) {
        let mut bits = 0;
        if event.readable {
            bits |= READABLE;
        }
        if event.writable {
            bits |= WRITABLE;
        }
        if event.read_closed {
            bits |= READ_CLOSED;
        }
        if event.write_closed {
            bits |= WRITE_CLOSED;
        }
        if event.error {
            bits |= ERROR;
        }
        self.set_ready_bits(bits);
    }

    /// Marks the source readable (a completion arrived, or a child exited).
    #[allow(dead_code)]
    pub(crate) fn set_readable(&self) {
        self.set_ready_bits(READABLE);
    }

    /// Marks the source writable.
    #[allow(dead_code)]
    pub(crate) fn set_writable(&self) {
        self.set_ready_bits(WRITABLE);
    }

    fn set_ready_bits(&self, bits: u8) {
        let mut state = self.state();
        state.ready |= bits;
        state.tick = state.tick.wrapping_add(1);
        let reader = if bits & Direction::Read.mask() != 0 {
            state.reader.take()
        } else {
            None
        };
        let writer = if bits & Direction::Write.mask() != 0 {
            state.writer.take()
        } else {
            None
        };
        drop(state);
        if let Some(waker) = reader {
            waker.wake();
        }
        if let Some(waker) = writer {
            waker.wake();
        }
    }

    /// Ready (with what was observed) once the source is ready in `direction`.
    pub(crate) fn poll_ready(
        &self,
        cx: &mut Context<'_>,
        direction: Direction,
    ) -> Poll<io::Result<ReadyEvent>> {
        let mut state = self.state();
        if state.shutdown {
            return Poll::Ready(Err(io::Error::other(
                "the runtime driving this I/O has shut down",
            )));
        }
        let ready = state.ready & direction.mask();
        if ready != 0 {
            return Poll::Ready(Ok(ReadyEvent {
                tick: state.tick,
                ready,
            }));
        }
        let slot = match direction {
            Direction::Read => &mut state.reader,
            Direction::Write => &mut state.writer,
        };
        match slot {
            Some(waker) if waker.will_wake(cx.waker()) => {}
            slot => *slot = Some(cx.waker().clone()),
        }
        Poll::Pending
    }

    /// Clears what `event` observed, unless newer readiness arrived since. Closed and error
    /// states stay: they are final.
    pub(crate) fn clear_readiness(&self, event: ReadyEvent) {
        let mut state = self.state();
        if state.tick == event.tick {
            state.ready &= !(event.ready & (READABLE | WRITABLE));
        }
    }

    pub(crate) fn shutdown(&self) {
        let mut state = self.state();
        state.shutdown = true;
        let reader = state.reader.take();
        let writer = state.writer.take();
        drop(state);
        if let Some(waker) = reader {
            waker.wake();
        }
        if let Some(waker) = writer {
            waker.wake();
        }
    }
}
