//! The sockets the async client and server run on.
//!
//! In order of precedence: switchy's own runtime (`switchy_async::net`, feature
//! `net-switchy`), Tokio's (`switchy_tcp`, feature `net-tokio`) for programs still on
//! the Tokio backend, or the switchy simulator's simulated TCP (`switchy_tcp`, feature
//! `net-simulator`).

#[cfg(not(any(
    feature = "net-switchy",
    feature = "net-tokio",
    feature = "net-simulator"
)))]
compile_error!(
    "switchy_http's `native` and `server` need a socket backend: enable `net-switchy`, `net-tokio` or `net-simulator`"
);

use std::{io, net::SocketAddr};

/// The tasks and timers of the runtime the sockets run on (deadlines, connection driver
/// tasks): `switchy_async`'s own, except that switchy's sockets built beside the simulator
/// need a native runtime, whose tasks and timers then go with them (a simulator timer polled
/// on a native runtime never elapses and wakes its task on every poll).
pub(crate) mod rt {
    #[cfg(all(feature = "net-switchy", any(feature = "http2", feature = "server")))]
    pub use switchy_async::net_runtime::task;
    #[cfg(feature = "net-switchy")]
    pub use switchy_async::net_runtime::time;
    #[cfg(all(
        not(feature = "net-switchy"),
        any(feature = "http2", feature = "server")
    ))]
    pub use switchy_async::task;
    #[cfg(not(feature = "net-switchy"))]
    pub use switchy_async::time;
}

/// A TCP connection.
#[cfg(feature = "net-switchy")]
pub type TcpStream = switchy_async::net::TcpStream;
/// A TCP connection.
#[cfg(all(feature = "net-tokio", not(feature = "net-switchy")))]
pub type TcpStream = switchy_tcp::TokioTcpStream;
/// A simulated TCP connection.
#[cfg(all(
    feature = "net-simulator",
    not(feature = "net-switchy"),
    not(feature = "net-tokio")
))]
pub type TcpStream = switchy_tcp::SimulatorTcpStream;

/// A TCP listener.
#[cfg(feature = "net-switchy")]
pub type TcpListener = switchy_async::net::TcpListener;
/// A TCP listener.
#[cfg(all(feature = "net-tokio", not(feature = "net-switchy")))]
pub type TcpListener = switchy_tcp::TokioTcpListener;
/// A simulated TCP listener.
#[cfg(all(
    feature = "net-simulator",
    not(feature = "net-switchy"),
    not(feature = "net-tokio")
))]
pub type TcpListener = switchy_tcp::SimulatorTcpListener;

/// Connect to `host:port` (an IPv6 host without brackets).
///
/// # Errors
///
/// * If resolving or connecting fails
pub async fn connect(host: &str, port: u16) -> io::Result<TcpStream> {
    #[cfg(feature = "net-switchy")]
    {
        let stream = TcpStream::connect((host, port)).await?;
        let _ = stream.set_nodelay(true);
        Ok(stream)
    }
    #[cfg(all(
        any(feature = "net-tokio", feature = "net-simulator"),
        not(feature = "net-switchy")
    ))]
    {
        let address = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        TcpStream::connect(&address).await
    }
}

/// Accept a connection.
///
/// # Errors
///
/// * If accepting fails
pub async fn accept(listener: &TcpListener) -> io::Result<(TcpStream, SocketAddr)> {
    #[cfg(feature = "net-switchy")]
    {
        listener.accept().await
    }
    #[cfg(all(
        any(feature = "net-tokio", feature = "net-simulator"),
        not(feature = "net-switchy")
    ))]
    {
        switchy_tcp::GenericTcpListener::accept(listener)
            .await
            .map_err(|error| match error {
                switchy_tcp::Error::IO(error) => error,
                other => io::Error::other(other),
            })
    }
}
