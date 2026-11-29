//! The operating system's readiness (or completion) queue behind the native driver.
//!
//! * macOS and the BSDs: `kqueue`, edge-triggered (`EV_CLEAR`), woken through `EVFILT_USER`.
//! * Linux and Android: `epoll`, edge-triggered (`EPOLLET`), woken through an `eventfd`.
//! * Windows: an I/O completion port (see `iocp`).
//!
//! Every source is registered once, for the directions it needs, and reports edges: the driver
//! keeps each source's readiness until an operation hits `WouldBlock`.

// Only Unix registers readiness sources, and only with sockets or processes.
#![cfg_attr(
    not(all(unix, any(feature = "net", feature = "process"))),
    allow(dead_code)
)]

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
pub use kqueue::Poller;

#[cfg(any(target_os = "linux", target_os = "android"))]
mod epoll;
#[cfg(any(target_os = "linux", target_os = "android"))]
pub use epoll::Poller;

#[cfg(windows)]
pub mod iocp;
#[cfg(windows)]
pub use iocp::Poller;

/// The token the poller's own wakeup is reported under.
pub const WAKE_TOKEN: u64 = u64::MAX;

/// Directions a source is registered for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interest {
    pub readable: bool,
    pub writable: bool,
}

impl Interest {
    pub const READABLE: Self = Self {
        readable: true,
        writable: false,
    };
    #[cfg_attr(not(feature = "process"), allow(dead_code))]
    pub const WRITABLE: Self = Self {
        readable: false,
        writable: true,
    };
    #[cfg_attr(not(feature = "net"), allow(dead_code))]
    pub const BOTH: Self = Self {
        readable: true,
        writable: true,
    };
}

/// What one event reported for a source.
#[derive(Debug, Clone, Copy, Default)]
pub struct Event {
    pub token: u64,
    pub readable: bool,
    pub writable: bool,
    pub read_closed: bool,
    pub write_closed: bool,
    pub error: bool,
}
