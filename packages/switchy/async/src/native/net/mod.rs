//! Networking for the native backend: TCP, UDP and Unix sockets (and Windows named pipes).

mod addr;
#[cfg(unix)]
pub mod tcp;
#[cfg(windows)]
#[path = "tcp_windows.rs"]
pub mod tcp;
#[cfg(unix)]
pub mod udp;
#[cfg(windows)]
#[path = "udp_windows.rs"]
pub mod udp;
#[cfg(unix)]
pub mod unix;
#[cfg(windows)]
pub mod windows;

pub use addr::{ToSocketAddrs, lookup_host};
pub use tcp::{TcpListener, TcpStream};
pub use udp::UdpSocket;
#[cfg(unix)]
pub use unix::{UnixListener, UnixStream};
