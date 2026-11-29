//! Networking for the native backend: TCP and Unix sockets (and Windows named pipes).

mod addr;
#[cfg(unix)]
pub mod tcp;
#[cfg(windows)]
#[path = "tcp_windows.rs"]
pub mod tcp;
#[cfg(unix)]
pub mod unix;
#[cfg(windows)]
pub mod windows;

pub use addr::{ToSocketAddrs, lookup_host};
pub use tcp::{TcpListener, TcpStream};
#[cfg(unix)]
pub use unix::{UnixListener, UnixStream};
