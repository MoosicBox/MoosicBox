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

use std::{
    io,
    net::{IpAddr, SocketAddr},
};

use switchy_async::socket::Keepalive;

/// Which of a host's addresses to connect to.
#[cfg(not(any(
    feature = "simulator",
    not(any(feature = "net-switchy", feature = "net-tokio"))
)))]
mod race;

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
    #[cfg(any(
        all(feature = "net-switchy", not(feature = "simulator")),
        all(feature = "net-tokio", not(feature = "simulator"))
    ))]
    {
        connect_addresses(resolve(host, port).await?).await
    }
    #[cfg(any(
        feature = "simulator",
        not(any(feature = "net-switchy", feature = "net-tokio"))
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

/// Why [`connect_to`] gave no connection.
pub enum ConnectError {
    /// No address is allowed. This is the first.
    Address(IpAddr),
    /// Resolving or connecting failed.
    Io(io::Error),
}

impl From<io::Error> for ConnectError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Connect to `host:port` at an address that is `allowed`. The others hear nothing (but the
/// simulator's, which has no lookup of its own, may see a connection that closes at once).
///
/// # Errors
///
/// * If resolving or connecting fails, or no address is allowed
pub async fn connect_to(
    host: &str,
    port: u16,
    allowed: impl Fn(IpAddr) -> bool + Send,
) -> Result<TcpStream, ConnectError> {
    #[cfg(not(any(
        feature = "simulator",
        not(any(feature = "net-switchy", feature = "net-tokio"))
    )))]
    {
        let addresses = allowed_of(resolve(host, port).await?, allowed)?;
        Ok(connect_addresses(addresses).await?)
    }
    #[cfg(any(
        feature = "simulator",
        not(any(feature = "net-switchy", feature = "net-tokio"))
    ))]
    {
        let stream = connect(host, port).await?;
        allowed_of(vec![peer_addr(&stream)?], allowed)?;
        Ok(stream)
    }
}

/// The addresses of `host` that are `allowed`, at `port`.
///
/// # Errors
///
/// * If resolving fails, or no address is allowed
#[cfg(feature = "http3")]
// (The simulator knows at once.)
#[cfg_attr(feature = "net-simulator", allow(clippy::unused_async))]
pub async fn lookup(
    host: &str,
    port: u16,
    allowed: impl Fn(IpAddr) -> bool + Send,
) -> Result<Vec<SocketAddr>, ConnectError> {
    if let Ok(address) = host.parse::<IpAddr>() {
        return allowed_of(vec![(address, port).into()], allowed);
    }
    #[cfg(not(any(
        feature = "simulator",
        not(any(feature = "net-switchy", feature = "net-tokio"))
    )))]
    let found = resolve(host, port).await?;
    #[cfg(any(
        feature = "simulator",
        not(any(feature = "net-switchy", feature = "net-tokio"))
    ))]
    let found = vec![(switchy_network::address_of(host), port).into()];
    allowed_of(found, allowed)
}

/// What the system says `host` is, with `port`.
#[cfg(not(any(
    feature = "simulator",
    not(any(feature = "net-switchy", feature = "net-tokio"))
)))]
async fn resolve(host: &str, port: u16) -> io::Result<Vec<SocketAddr>> {
    if let Ok(address) = host.parse::<IpAddr>() {
        return Ok(vec![(address, port).into()]);
    }
    #[cfg(feature = "net-switchy")]
    {
        Ok(switchy_async::net::lookup_host((host, port))
            .await?
            .collect())
    }
    #[cfg(not(feature = "net-switchy"))]
    {
        let host = host.to_owned();
        switchy_async::task::spawn_blocking(move || {
            std::net::ToSocketAddrs::to_socket_addrs(&(host.as_str(), port)).map(Iterator::collect)
        })
        .await
        .map_err(io::Error::other)?
    }
}

/// Connect to the first of `addresses` that answers. Small writes are sent at once: a request
/// does not wait until the one before it was acknowledged.
#[cfg(not(any(
    feature = "simulator",
    not(any(feature = "net-switchy", feature = "net-tokio"))
)))]
async fn connect_addresses(addresses: Vec<SocketAddr>) -> io::Result<TcpStream> {
    let stream = race::first_of(race::by_turns(addresses), |address| async move {
        #[cfg(feature = "net-switchy")]
        {
            TcpStream::connect(address).await
        }
        #[cfg(not(feature = "net-switchy"))]
        {
            TcpStream::connect(&address.to_string()).await
        }
    })
    .await?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

/// Those of `found` that are allowed.
fn allowed_of(
    found: Vec<SocketAddr>,
    allowed: impl Fn(IpAddr) -> bool,
) -> Result<Vec<SocketAddr>, ConnectError> {
    let first = found.first().map(SocketAddr::ip);
    let kept: Vec<_> = (found.into_iter())
        .filter(|address| allowed(address.ip()))
        .collect();
    match first {
        Some(first) if kept.is_empty() => Err(ConnectError::Address(first)),
        _ => Ok(kept),
    }
}

/// The address at the other end of `stream`.
///
/// # Errors
///
/// * If the operating system does not know it
pub fn peer_addr(stream: &TcpStream) -> io::Result<SocketAddr> {
    #[cfg(all(feature = "net-switchy", not(feature = "simulator")))]
    {
        stream.peer_addr()
    }
    #[cfg(any(feature = "simulator", not(feature = "net-switchy")))]
    {
        switchy_tcp::GenericTcpStream::peer_addr(stream)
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

#[cfg(test)]
mod tests {
    use super::{ConnectError, allowed_of};

    #[test]
    fn only_allowed_addresses_are_kept() {
        let found = || {
            ["10.0.0.1:80", "[::1]:80", "192.0.2.1:80"]
                .map(|text| text.parse().unwrap())
                .to_vec()
        };
        let kept = allowed_of(found(), |address| !address.is_loopback())
            .ok()
            .unwrap();
        assert_eq!(kept, [found()[0], found()[2]]);
        let refused = allowed_of(found(), |_| false).err();
        assert!(matches!(refused, Some(ConnectError::Address(first)) if first == found()[0].ip()));
        assert!(allowed_of(Vec::new(), |_| false).is_ok());
    }
}
