//! The app's end: an address on its own machine that stands for the server.

use std::{
    collections::BTreeMap,
    io,
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use async_trait::async_trait;
use switchy_async::{task::JoinHandle, time::sleep};
use switchy_connect::{
    Backend, Link,
    admission::Refusal,
    forward::{FallbackReason, ForwardConfig, ForwardError, Refusal as ForwardRefusal, tunnel},
    node::Node,
    pool::PoolError,
};
use switchy_p2p::{PeerAddr, PeerId, SecretKey};
use switchy_tcp::TcpListener;
use thiserror::Error;

use crate::{HTTP_TARGET, PROTOCOL, UNKNOWN_DEVICE};

/// How long to try to reach a server.
const DIAL_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a connection waits before it asks a server again that has no room for it.
const BUSY_PAUSE: Duration = Duration::from_millis(250);

/// How long to wait before accepting again after that failed.
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

/// Why there is no connection to a server.
#[derive(Debug, Error)]
pub enum OpenError {
    /// The server doesn't know this device.
    #[error("The server doesn't know this device")]
    UnknownDevice,
    /// The server and this device have no version of the protocol in common, so one of them must
    /// be updated.
    #[error("The app and the server need the same version: update the older one")]
    Unsupported,
    /// The server can't be reached.
    #[error("Can't reach the server: {0}")]
    Unreachable(PoolError),
    /// There is no local address to give the connection.
    #[error("Can't listen on this device: {0}")]
    Listen(io::Error),
}

impl From<PoolError> for OpenError {
    fn from(error: PoolError) -> Self {
        let refusal = error.connect_error().and_then(Refusal::of);
        if refusal.is_some_and(|refusal| refusal.code == UNKNOWN_DEVICE) {
            Self::UnknownDevice
        } else if error.is_unsupported() {
            Self::Unsupported
        } else {
            Self::Unreachable(error)
        }
    }
}

/// Connects this device to servers.
#[derive(Debug)]
pub struct DirectClient {
    node: Arc<Node>,
    in_use: InUse,
}

/// The servers with a [`DirectConnection`], or one that is being opened, and how many each has.
#[derive(Clone, Debug, Default)]
struct InUse(Arc<Mutex<BTreeMap<PeerId, usize>>>);

impl InUse {
    fn servers(&self) -> MutexGuard<'_, BTreeMap<PeerId, usize>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn hold(&self, node: Arc<Node>, server: PeerId) -> Hold {
        *self.servers().entry(server).or_default() += 1;
        Hold {
            node,
            in_use: self.clone(),
            server,
        }
    }
}

/// Keeps the link to a server. The last one dropped closes it.
#[derive(Debug)]
struct Hold {
    node: Arc<Node>,
    in_use: InUse,
    server: PeerId,
}

impl Drop for Hold {
    fn drop(&mut self) {
        let mut servers = self.in_use.servers();
        if let Some(count) = servers.get_mut(&self.server) {
            *count -= 1;
            if *count > 0 {
                return;
            }
        }
        servers.remove(&self.server);
        if let Some(link) = self.node.pool().existing(&self.server) {
            close_unused(&link);
        }
        // Whoever opens the server next finds the link closed, and dials
        drop(servers);
    }
}

fn close_unused(link: &Link) {
    link.close(0, b"not in use");
}

impl DirectClient {
    /// A device servers know by `key`, reaching them over `network`, which must be known to
    /// others by `key` too.
    #[must_use]
    pub fn new(key: SecretKey, network: impl Backend) -> Self {
        let in_use = InUse::default();
        let used = in_use.clone();
        let node = Node::builder(key)
            .protocol(PROTOCOL)
            .backend(network)
            .dial_timeout(DIAL_TIMEOUT)
            .forward_config(ForwardConfig::new())
            .on_link(move |server, link| {
                // Its last connection was dropped while it was dialed
                if !used.servers().contains_key(server) {
                    close_unused(link);
                }
            })
            .build();
        Self {
            node: Arc::new(node),
            in_use,
        }
    }

    /// Connects to `server`, and offers it at a local address of this device.
    ///
    /// # Errors
    ///
    /// * [`OpenError::UnknownDevice`] if the server doesn't know this device
    /// * [`OpenError::Unsupported`] if the server and this device need the same version
    /// * [`OpenError::Unreachable`] if the server can't be reached
    /// * [`OpenError::Listen`] if this device has no local address to give
    pub async fn open(&self, server: PeerAddr) -> Result<DirectConnection, OpenError> {
        let hold = self.in_use.hold(self.node.clone(), server.id);
        self.node.connect(server.clone()).await?;

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| OpenError::Listen(io::Error::other(e)))?;
        let addr = listener.local_addr().map_err(OpenError::Listen)?;

        let node = self.node.clone();
        let open = move || {
            let node = node.clone();
            let server = server.clone();
            async move {
                loop {
                    return match node.forward_to(server.clone(), HTTP_TARGET).await {
                        Ok(forwarded) => Ok(Ok(forwarded)),
                        // It has as many connections as it takes, so wait for one to end
                        Err(
                            ForwardError::NoFallback(FallbackReason::Busy(_))
                            | ForwardError::Refused(ForwardRefusal::Busy),
                        ) => {
                            sleep(BUSY_PAUSE).await;
                            continue;
                        }
                        Err(ForwardError::Refused(refusal)) => Ok(Err(refusal)),
                        Err(e) => Err(io::Error::other(e)),
                    };
                }
            }
        };
        let on_error = Arc::new(|e: &io::Error| log::warn!("Direct connection: {e}"));
        let serving = switchy_async::task::spawn(async move {
            if let Err(e) = tunnel::serve(Persistent(listener), open, Some(on_error)).await {
                log::error!("Direct connection stopped listening: {e}");
            }
        });

        Ok(DirectConnection {
            addr,
            serving,
            _hold: hold,
        })
    }

    /// Ends the connections to every server.
    pub async fn close(&self) {
        self.node.close(0, b"app closed").await;
    }
}

/// A server's address on this device, until it's dropped.
///
/// It stays the same while the link to the server moves between networks, or is lost and dialed
/// again. The link is closed with the last connection to the server.
#[derive(Debug)]
pub struct DirectConnection {
    addr: SocketAddr,
    serving: JoinHandle<()>,
    _hold: Hold,
}

impl DirectConnection {
    /// The server's URL on this device, to use in place of the server's own.
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for DirectConnection {
    fn drop(&mut self) {
        self.serving.abort();
    }
}

/// A listener that goes on after an `accept` failed, such as for want of file descriptors, which
/// would otherwise leave the app with an address that nobody answers.
struct Persistent<L>(L);

#[async_trait]
impl<L: tunnel::Listener> tunnel::Listener for Persistent<L> {
    type Stream = L::Stream;

    async fn accept(&self) -> io::Result<Self::Stream> {
        let mut failed = false;
        loop {
            match self.0.accept().await {
                Ok(stream) => return Ok(stream),
                Err(e) => {
                    if !failed {
                        log::error!("Failed to accept a connection of the app, trying again: {e}");
                    }
                    failed = true;
                    sleep(ACCEPT_PAUSE).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use switchy_async::io::DuplexStream;
    use switchy_connect::forward::tunnel::Listener;
    use switchy_p2p::simulator::simulate;

    use super::*;

    /// Fails as often as it says before it accepts.
    struct Failing(AtomicUsize);

    #[async_trait]
    impl Listener for Failing {
        type Stream = DuplexStream;

        async fn accept(&self) -> io::Result<DuplexStream> {
            if self.0.load(Ordering::SeqCst) == 0 {
                return Ok(switchy_async::io::duplex(1).0);
            }
            self.0.fetch_sub(1, Ordering::SeqCst);
            Err(io::Error::other("too many open files"))
        }

        fn local_addr(&self) -> io::Result<SocketAddr> {
            Err(io::Error::other("nowhere"))
        }
    }

    #[test]
    fn accepting_goes_on_after_failures() {
        simulate(1, || async {
            let listener = Persistent(Failing(AtomicUsize::new(3)));

            assert!(listener.accept().await.is_ok());
            assert_eq!(listener.0.0.load(Ordering::SeqCst), 0);
        });
    }
}
