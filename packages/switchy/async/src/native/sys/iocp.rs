//! Windows: an I/O completion port.
//!
//! Windows reports completions, not readiness. Every overlapped operation the native backend
//! starts is a heap-allocated op whose first field is an [`Op`] header holding its
//! `OVERLAPPED`; the port hands the pointer back when the operation completes, and
//! [`Poller::poll`] calls the op's completion function right there (which stores the result in
//! its I/O object and wakes the waiting task). The port's own wakeup is a posted packet with
//! [`WAKE_TOKEN`] as its key.

use std::{io, ptr, time::Duration};

use windows_sys::Win32::{
    Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_TIMEOUT},
    System::{
        IO::{
            CreateIoCompletionPort, GetQueuedCompletionStatusEx, OVERLAPPED, OVERLAPPED_ENTRY,
            PostQueuedCompletionStatus,
        },
        Threading::INFINITE,
    },
};

use super::{Event, WAKE_TOKEN};

const MAX_EVENTS: usize = 256;

/// The header every overlapped operation starts with.
#[repr(C)]
pub struct Op {
    /// Handed to the OS; must stay first (the port returns a pointer to it).
    pub overlapped: OVERLAPPED,
    /// Called once with this op when its completion is dequeued. It owns the op from then on
    /// (it reconstructs and drops the allocation the op lives in).
    pub complete: unsafe fn(*mut Self),
}

impl Op {
    /// A zeroed `OVERLAPPED` with `complete` as the completion function.
    #[must_use]
    pub fn new(complete: unsafe fn(*mut Self)) -> Self {
        Self {
            // SAFETY: `OVERLAPPED` is plain old data; all-zero is its initial state.
            overlapped: unsafe { std::mem::zeroed() },
            complete,
        }
    }
}

/// The completion key of the port's own wakeups.
fn wake_key() -> usize {
    usize::try_from(WAKE_TOKEN).unwrap_or(usize::MAX)
}

/// An I/O completion port.
#[derive(Debug)]
pub struct Poller {
    port: HANDLE,
}

// SAFETY: a completion port handle is used from any thread by design.
unsafe impl Send for Poller {}
// SAFETY: as above; every call on it is thread-safe.
unsafe impl Sync for Poller {}

impl Poller {
    pub fn new() -> io::Result<Self> {
        // SAFETY: creates a new port, owned here.
        let port = unsafe { CreateIoCompletionPort(INVALID_HANDLE_VALUE, ptr::null_mut(), 0, 0) };
        if port.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { port })
    }

    /// Associates `handle` (a file, pipe or socket opened for overlapped I/O) with the port.
    pub fn associate(&self, handle: HANDLE) -> io::Result<()> {
        // SAFETY: `handle` is a live handle the caller owns; key 0 marks I/O completions.
        let port = unsafe { CreateIoCompletionPort(handle, self.port, 0, 0) };
        if port.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Waits for completions (at most `timeout`; `None` waits indefinitely), running each op's
    /// completion function; reports only the port's own wakeups as events.
    pub fn poll(&self, events: &mut Vec<Event>, timeout: Option<Duration>) -> io::Result<()> {
        let mut entries = [OVERLAPPED_ENTRY::default(); MAX_EVENTS];
        let mut count = 0_u32;
        let ms = timeout.map_or(INFINITE, |t| {
            // Round up, so a short timeout does not become a busy zero-timeout loop.
            let ms = t.as_millis() + u128::from(t.subsec_nanos() % 1_000_000 != 0);
            u32::try_from(ms).unwrap_or(INFINITE - 1)
        });
        // SAFETY: `entries` has room for `MAX_EVENTS` entries; `count` receives how many.
        let ok = unsafe {
            GetQueuedCompletionStatusEx(
                self.port,
                entries.as_mut_ptr(),
                u32::try_from(MAX_EVENTS).unwrap_or(u32::MAX),
                &raw mut count,
                ms,
                0,
            )
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == i32::try_from(WAIT_TIMEOUT).ok() {
                return Ok(());
            }
            return Err(err);
        }
        for entry in &entries[..usize::try_from(count).unwrap_or(0)] {
            if entry.lpCompletionKey == wake_key() {
                events.push(Event {
                    token: WAKE_TOKEN,
                    ..Event::default()
                });
                continue;
            }
            if entry.lpOverlapped.is_null() {
                continue;
            }
            let op = entry.lpOverlapped.cast::<Op>();
            // SAFETY: every overlapped operation started on a handle associated with this
            // port is an `Op` (its `OVERLAPPED` first), leaked until this completion, which
            // hands ownership to its completion function.
            unsafe { ((*op).complete)(op) };
        }
        Ok(())
    }

    /// Wakes a thread blocked in [`Self::poll`] (or the next one to call it).
    pub fn wake(&self) -> io::Result<()> {
        // SAFETY: posts a packet with no overlapped pointer.
        let ok = unsafe { PostQueuedCompletionStatus(self.port, 0, wake_key(), ptr::null()) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

impl Drop for Poller {
    fn drop(&mut self) {
        // SAFETY: closes the port we own.
        unsafe { CloseHandle(self.port) };
    }
}
