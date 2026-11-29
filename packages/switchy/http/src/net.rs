//! The sockets the async client and server run on: switchy's own runtime
//! (`switchy_async::net`, feature `net-switchy`) or Tokio's (`switchy_tcp`, feature
//! `net-tokio`) for programs still on the Tokio backend.

#[cfg(not(any(feature = "net-switchy", feature = "net-tokio")))]
compile_error!(
    "switchy_http's `native` and `server` need a socket backend: enable `net-switchy` or `net-tokio`"
);

use std::{io, net::SocketAddr};

/// A TCP connection.
#[cfg(feature = "net-switchy")]
pub type TcpStream = switchy_async::net::TcpStream;
/// A TCP connection.
#[cfg(all(feature = "net-tokio", not(feature = "net-switchy")))]
pub type TcpStream = switchy_tcp::TokioTcpStream;

/// A TCP listener.
#[cfg(feature = "net-switchy")]
pub type TcpListener = switchy_async::net::TcpListener;
/// A TCP listener.
#[cfg(all(feature = "net-tokio", not(feature = "net-switchy")))]
pub type TcpListener = switchy_tcp::TokioTcpListener;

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
    #[cfg(all(feature = "net-tokio", not(feature = "net-switchy")))]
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
    #[cfg(all(feature = "net-tokio", not(feature = "net-switchy")))]
    {
        switchy_tcp::GenericTcpListener::accept(listener)
            .await
            .map_err(|error| match error {
                switchy_tcp::Error::IO(error) => error,
                other => io::Error::other(other),
            })
    }
}
