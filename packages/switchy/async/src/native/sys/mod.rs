//! The operating system's readiness (or completion) queue behind the native driver.
//!
//! * macOS and the BSDs: `kqueue`, edge-triggered (`EV_CLEAR`), woken through `EVFILT_USER`.
//! * Linux and Android: `epoll`, edge-triggered (`EPOLLET`), woken through an `eventfd`.
//! * Windows: an I/O completion port (see `iocp`).
//!
//! Every source is registered once, for the directions it needs, and reports edges: the driver
//! keeps each source's readiness until an operation hits `WouldBlock`.

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly"
))]
mod kqueue;
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "netbsd",
    target_os = "openbsd",
    target_os = "dragonfly"
))]
pub(crate) use kqueue::Poller;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod epoll;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub(crate) use epoll::Poller;

#[cfg(windows)]
pub(crate) mod iocp;
#[cfg(windows)]
pub(crate) use iocp::Poller;

/// The token the poller's own wakeup is reported under.
pub(crate) const WAKE_TOKEN: u64 = u64::MAX;

/// Directions a source is registered for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Interest {
    pub(crate) readable: bool,
    pub(crate) writable: bool,
}

impl Interest {
    pub(crate) const READABLE: Self = Self {
        readable: true,
        writable: false,
    };
    pub(crate) const WRITABLE: Self = Self {
        readable: false,
        writable: true,
    };
    pub(crate) const BOTH: Self = Self {
        readable: true,
        writable: true,
    };
}

/// What one event reported for a source.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Event {
    pub(crate) token: u64,
    pub(crate) readable: bool,
    pub(crate) writable: bool,
    pub(crate) read_closed: bool,
    pub(crate) write_closed: bool,
    pub(crate) error: bool,
}
