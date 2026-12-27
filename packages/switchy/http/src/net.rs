//! The sockets the async client and server run on.
//!
//! In order of precedence: the simulation run's (`switchy_tcp`'s simulator) with the
//! `simulator` feature, switchy's own runtime's (`switchy_async::net`, feature
//! `net-switchy`), Tokio's (`switchy_tcp`, feature `net-tokio`) for programs still on the
//! Tokio backend, or the simulation run's again with only `net-simulator`.

#[cfg(not(any(
    feature = "net-switchy",
    feature = "net-tokio",
    feature = "net-simulator"
)))]
compile_error!(
    "switchy_http's `native` and `server` need a socket backend: enable `net-switchy`, `net-tokio` or `net-simulator`"
);

use std::{io, net::SocketAddr};

use switchy_async::socket::Keepalive;

pub(crate) use backend::rt;
pub use backend::{TcpListener, TcpStream};

/// Whether connections are the simulation run's rather than the operating system's.
///
/// The client then neither reads the system (its trust store and proxy variables) nor encrypts,
/// unless it is given the configuration to use.
pub const SIMULATED: bool = cfg!(any(
    feature = "simulator",
    not(any(feature = "net-switchy", feature = "net-tokio"))
));

/// Switchy's own sockets. Built beside the simulator they need a native runtime, whose tasks
/// and timers then go with them (a simulator timer polled on a native runtime never elapses
/// and wakes its task on every poll).
#[cfg(all(feature = "net-switchy", not(feature = "simulator")))]
mod backend {
    /// The tasks and timers of the runtime the sockets run on.
    pub mod rt {
        #[cfg(any(feature = "http2", feature = "server"))]
        pub use switchy_async::net_runtime::task;
        pub use switchy_async::net_runtime::time;
    }

    /// A TCP connection.
    pub type TcpStream = switchy_async::net::TcpStream;
    /// A TCP listener.
    pub type TcpListener = switchy_async::net::TcpListener;
}

/// `switchy_tcp`'s sockets: Tokio's, or the simulation run's.
#[cfg(any(feature = "simulator", not(feature = "net-switchy")))]
mod backend {
    /// The tasks and timers of the runtime the sockets run on.
    pub mod rt {
        #[cfg(any(feature = "http2", feature = "server"))]
        pub use switchy_async::task;
        pub use switchy_async::time;
    }

    /// A TCP connection.
    #[cfg(all(feature = "net-tokio", not(feature = "simulator")))]
    pub type TcpStream = switchy_tcp::TokioTcpStream;
    /// A TCP listener.
    #[cfg(all(feature = "net-tokio", not(feature = "simulator")))]
    pub type TcpListener = switchy_tcp::TokioTcpListener;

    /// A simulated TCP connection.
    #[cfg(all(
        feature = "net-simulator",
        any(feature = "simulator", not(feature = "net-tokio"))
    ))]
    pub type TcpStream = switchy_tcp::SimulatorTcpStream;
    /// A simulated TCP listener.
    #[cfg(all(
        feature = "net-simulator",
        any(feature = "simulator", not(feature = "net-tokio"))
    ))]
    pub type TcpListener = switchy_tcp::SimulatorTcpListener;
}

/// Connect to `host:port` (an IPv6 host without brackets).
///
/// # Errors
///
/// * If resolving or connecting fails
pub async fn connect(host: &str, port: u16) -> io::Result<TcpStream> {
    #[cfg(all(feature = "net-switchy", not(feature = "simulator")))]
    {
        let stream = TcpStream::connect((host, port)).await?;
        let _ = stream.set_nodelay(true);
        Ok(stream)
    }
    #[cfg(any(feature = "simulator", not(feature = "net-switchy")))]
    {
        let address = if host.contains(':') {
            format!("[{host}]:{port}")
        } else {
            format!("{host}:{port}")
        };
        TcpStream::connect(&address).await
    }
}

/// Have the operating system ask a silent peer whether it is still there.
///
/// # Errors
///
/// * If the operating system refuses the option
pub fn set_keepalive(stream: &TcpStream, keepalive: Keepalive) -> io::Result<()> {
    #[cfg(all(feature = "net-switchy", not(feature = "simulator")))]
    {
        switchy_async::socket::set_keepalive(stream, Some(keepalive))
    }
    #[cfg(any(feature = "simulator", not(feature = "net-switchy")))]
    {
        stream.set_keepalive(Some(keepalive))
    }
}

/// Accept a connection.
///
/// # Errors
///
/// * If accepting fails
pub async fn accept(listener: &TcpListener) -> io::Result<(TcpStream, SocketAddr)> {
    #[cfg(all(feature = "net-switchy", not(feature = "simulator")))]
    {
        listener.accept().await
    }
    #[cfg(any(feature = "simulator", not(feature = "net-switchy")))]
    {
        switchy_tcp::GenericTcpListener::accept(listener)
            .await
            .map_err(|error| match error {
                switchy_tcp::Error::IO(error) => error,
                other => io::Error::other(other),
            })
    }
}
