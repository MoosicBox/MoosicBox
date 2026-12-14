//! Loopback tunnels: forwards offered to local programs as TCP ports.
//!
//! * [`serve`]: every connection a local listener accepts is forwarded to
//!   a remote target, each on a forward of its own (a local port standing
//!   for a remote service).
//! * [`offer`]: one forward already opened, offered on a fresh port for one
//!   connection that proves itself with a random token: a caller hears the
//!   acceptor's refusal (no such target, not allowed) as an answer before
//!   any port exists, and another local process that finds the port gets
//!   nothing.
//!
//! The listener is the application's ([`Listener`]): bound on loopback,
//! through whatever socket layer (and permissions) it runs on. With the
//! `tcp` feature, `switchy_tcp`'s listener is one.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use switchy_async::io::AsyncReadExt as _;
use switchy_async::sync::watch;
use switchy_async::time::{Instant, timeout};

use super::serve::join;
use super::{ByteStream, Forwarded, Refusal};

/// Bytes of the token a connection to an [`Offer`] must send first.
pub const TOKEN_LEN: usize = 16;

/// How long an offered port waits for the token once a connection is
/// accepted.
pub const TOKEN_WAIT: Duration = Duration::from_secs(5);

/// A local listener a tunnel takes connections from.
#[async_trait]
pub trait Listener: Send + Sync + 'static {
    /// The connections it accepts.
    type Stream: ByteStream;

    /// The next connection.
    ///
    /// # Errors
    ///
    /// * The listener failed (a tunnel ends with it)
    async fn accept(&self) -> io::Result<Self::Stream>;

    /// The next connection, with where it came from when the listener
    /// knows (a TCP peer's address); by default [`Self::accept`]'s, from
    /// nowhere known.
    ///
    /// # Errors
    ///
    /// * As [`Self::accept`]
    async fn accept_from(&self) -> io::Result<(Self::Stream, Option<SocketAddr>)> {
        self.accept().await.map(|stream| (stream, None))
    }

    /// Where it listens.
    ///
    /// # Errors
    ///
    /// * The socket layer cannot say
    fn local_addr(&self) -> io::Result<SocketAddr>;
}

#[cfg(feature = "tcp")]
#[async_trait]
impl Listener for switchy_tcp::TcpListener {
    type Stream = switchy_tcp::TcpStream;

    async fn accept(&self) -> io::Result<Self::Stream> {
        self.accept_from().await.map(|(stream, _)| stream)
    }

    async fn accept_from(&self) -> io::Result<(Self::Stream, Option<SocketAddr>)> {
        switchy_tcp::GenericTcpListener::accept(self)
            .await
            .map(|(stream, peer)| (stream, Some(peer)))
            .map_err(|error| match error {
                switchy_tcp::Error::IO(error) => error,
                error => io::Error::other(error.to_string()),
            })
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Self::local_addr(self)
    }
}

/// Hears why a tunnel's connection ended in failure ([`serve`]).
pub type OnTunnelError = Arc<dyn Fn(&io::Error) + Send + Sync>;

/// Where to connect, once, and what to send first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offer {
    /// The listener's address.
    pub address: SocketAddr,
    /// The token the connection sends before anything else.
    pub token: [u8; TOKEN_LEN],
}

/// Offer `stream` (a forward's, say: [`Forwarded::stream`]) on `listener`
/// for one connection, for `wait`.
///
/// Returns the offer and the relay, which the caller runs (spawns): it
/// accepts connections until one sends the [`Offer::token`] as its first
/// [`TOKEN_LEN`] bytes (within [`TOKEN_WAIT`]; any other is dropped), closes
/// the listener, and copies bytes both ways between that connection and
/// `stream` until both directions ended. It ends with an error after
/// `wait` without such a connection, and `stream` with it.
///
/// # Errors
///
/// * The listener's address cannot be read
/// * No secure randomness is available for the token
pub fn offer<L: Listener>(
    listener: L,
    stream: impl ByteStream,
    wait: Duration,
) -> io::Result<(Offer, impl Future<Output = io::Result<()>> + Send + 'static)> {
    let mut token = [0; TOKEN_LEN];
    switchy_random::secure_fill_bytes(&mut token)
        .map_err(|_| io::Error::other("no secure randomness for a tunnel token"))?;
    let address = listener.local_addr()?;
    Ok((
        Offer { address, token },
        relay(listener, stream, token, wait),
    ))
}

async fn relay<L: Listener>(
    listener: L,
    stream: impl ByteStream,
    token: [u8; TOKEN_LEN],
    wait: Duration,
) -> io::Result<()> {
    let deadline = Instant::now() + wait;
    let client = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let mut client = timeout(left, listener.accept()).await.map_err(|_| {
            io::Error::new(io::ErrorKind::TimedOut, "nobody connected to the tunnel")
        })??;
        let mut sent = [0; TOKEN_LEN];
        let read = timeout(TOKEN_WAIT, client.read_exact(&mut sent)).await;
        // Compare every byte, so timing says nothing about a wrong token.
        let matches = sent
            .iter()
            .zip(token)
            .fold(0, |differ, (a, b)| differ | (a ^ b))
            == 0;
        if matches!(read, Ok(Ok(_))) && matches {
            break client;
        }
        // A stranger, or a connection that never sent the token: keep
        // waiting for the one that does.
    };
    // The port served its one connection.
    drop(listener);
    let (recv, send) = switchy_async::io::split(client);
    join(stream, recv, send)
        .await
        .map_err(|error| io::Error::new(error.kind(), format!("tunnel: {error}")))
}

/// Forward every connection `listener` accepts.
///
/// Each opens a forward with `open` ([`Node::forward`](crate::node::Node::forward) to the remote
/// target, say) and is joined to its stream until both directions ended.
/// A connection whose forward is refused, fails, or carries datagrams is
/// closed; `on_error` hears why (and of a joined connection that failed),
/// when given.
///
/// Runs until the listener fails; every connection still joined ends
/// when it does (or when this future is dropped).
///
/// # Errors
///
/// * The listener's failure
pub async fn serve<L, F, Fut>(
    listener: L,
    open: F,
    on_error: Option<OnTunnelError>,
) -> io::Result<()>
where
    L: Listener,
    F: Fn() -> Fut + Send + Sync + 'static,
    Fut: Future<Output = io::Result<Result<Forwarded, Refusal>>> + Send + 'static,
{
    let open = Arc::new(open);
    let (stop, stopped) = watch::channel(());
    let ended = loop {
        let client = match listener.accept().await {
            Ok(client) => client,
            Err(error) => break error,
        };
        let open = Arc::clone(&open);
        let on_error = on_error.clone();
        let mut stopped = stopped.clone();
        drop(switchy_async::task::spawn(async move {
            let joined = async {
                let forwarded = match open().await {
                    Ok(Ok(forwarded)) if !forwarded.datagrams => forwarded,
                    Ok(Ok(_)) => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "the target carries datagrams, not a byte stream",
                        ));
                    }
                    Ok(Err(refusal)) => {
                        return Err(io::Error::new(
                            io::ErrorKind::ConnectionRefused,
                            refusal.to_string(),
                        ));
                    }
                    Err(error) => return Err(error),
                };
                let (recv, send) = switchy_async::io::split(client);
                join(forwarded.stream, recv, send).await
            };
            switchy_async::select! {
                joined = joined => {
                    if let (Err(error), Some(on_error)) = (joined, on_error) {
                        on_error(&error);
                    }
                }
                _ = stopped.changed() => {}
            }
        }));
    };
    drop(stop);
    Err(ended)
}
