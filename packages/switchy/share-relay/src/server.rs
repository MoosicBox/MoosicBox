//! A whole relay: hosts accepted on an endpoint, visitors on a listener,
//! and a blocklist file kept current (the `server` feature).

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use switchy_async::sync::watch;
use switchy_connect::forward::tunnel::Listener;
use switchy_connect::node::{Spawner, Task};
use switchy_p2p::Endpoint;
use switchy_rustls::rustls;

use crate::front::{ClientAddr, Front, FrontLimits, Site};
use crate::relay::{ShareRelay, accept_hosts, default_spawner};

/// How often a blocklist file is read again by default.
pub const BLOCKLIST_INTERVAL: Duration = Duration::from_secs(30);

/// How long a failed accept on the public listener waits before the next.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);

/// A relay to start: its core, its front, and how it runs (see
/// [`Self::start`]).
pub struct Server {
    relay: Arc<ShareRelay>,
    front: Front,
    blocklist: Option<(PathBuf, Duration)>,
    spawner: Spawner,
}

impl fmt::Debug for Server {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Server")
            .field("front", &self.front)
            .field("blocklist", &self.blocklist)
            .finish_non_exhaustive()
    }
}

impl Server {
    /// `relay`, its front answering as `site` says, over plain HTTP.
    #[must_use]
    pub fn new(relay: Arc<ShareRelay>, site: Arc<dyn Site>) -> Self {
        Self {
            front: Front::new(Arc::clone(&relay), site),
            relay,
            blocklist: None,
            spawner: default_spawner(),
        }
    }

    /// Serve HTTPS on the public port too, with `config`.
    #[must_use]
    pub fn with_tls(mut self, config: Arc<rustls::ServerConfig>) -> Self {
        self.front = self.front.with_tls(config);
        self
    }

    /// Bound visitors' connections with `limits` instead of
    /// [`FrontLimits::default`] (see [`Front::with_limits`]).
    #[must_use]
    pub fn with_limits(mut self, limits: FrontLimits) -> Self {
        self.front = self.front.with_limits(limits);
        self
    }

    /// Read visitors' addresses as `client_addr` says (see
    /// [`Front::with_client_addr`]); by default, from the connections the
    /// listener accepts.
    #[must_use]
    pub fn with_client_addr(mut self, client_addr: ClientAddr) -> Self {
        self.front = self.front.with_client_addr(client_addr);
        self
    }

    /// Keep the blocklist from the file at `path`, read at the start and
    /// every `interval` after ([`ShareRelay::set_blocked`]); while the file
    /// can't be read, the last list stays.
    #[must_use]
    pub fn with_blocklist(mut self, path: impl Into<PathBuf>, interval: Duration) -> Self {
        self.blocklist = Some((path.into(), interval));
        self
    }

    /// Run every task (accepting hosts, serving each host and each visitor,
    /// reading the blocklist) with `spawner` instead of `switchy_async`'s
    /// spawn: on a runtime, or in a scope, of the application's choosing.
    #[must_use]
    pub fn with_spawner(mut self, spawner: impl Fn(Task) + Send + Sync + 'static) -> Self {
        self.spawner = Arc::new(spawner);
        self
    }

    /// Start: accept hosts on `endpoint` (bound for the relay's
    /// [`PublishConfig::protocol`](switchy_connect::publish::PublishConfig::protocol))
    /// and visitors on `listener` (the public HTTP(S) port), until
    /// [`Running::stop`].
    ///
    /// # Errors
    ///
    /// * The listener's address can't be read
    pub fn start<E: Endpoint, L: Listener>(
        self,
        endpoint: E,
        listener: L,
    ) -> io::Result<Running<E>> {
        let http = listener.local_addr()?;
        let (stop, stopped) = watch::channel(false);
        let Self {
            relay,
            front,
            blocklist,
            spawner,
        } = self;

        let hosts = endpoint.clone();
        let (accepting, host_spawner) = (Arc::clone(&relay), Arc::clone(&spawner));
        let mut until = stopped.clone();
        spawner(Box::pin(async move {
            switchy_async::select! {
                () = accept_hosts(&hosts, &accepting, Some(&host_spawner)) => {}
                _ = until.wait_for(|stopped| *stopped) => {}
            }
        }));

        let visit_spawner = Arc::clone(&spawner);
        let mut until = stopped.clone();
        spawner(Box::pin(async move {
            switchy_async::select! {
                () = visitors(listener, front, visit_spawner) => {}
                _ = until.wait_for(|stopped| *stopped) => {}
            }
        }));

        if let Some((path, interval)) = blocklist {
            let blocking = Arc::clone(&relay);
            let mut until = stopped;
            spawner(Box::pin(async move {
                switchy_async::select! {
                    () = keep_blocklist(&blocking, &path, interval) => {}
                    _ = until.wait_for(|stopped| *stopped) => {}
                }
            }));
        }
        Ok(Running {
            relay,
            http,
            endpoint,
            stop,
        })
    }
}

/// Serve every visitor `listener` accepts, each in its own task.
async fn visitors<L: Listener>(listener: L, front: Front, spawner: Spawner) {
    loop {
        let Ok((stream, peer)) = listener.accept_from().await else {
            switchy_async::time::sleep(ACCEPT_RETRY).await;
            continue;
        };
        let front = front.clone();
        spawner(Box::pin(async move {
            if let Err(error) = front.serve_from(stream, peer).await {
                log::debug!("share relay: a visit ended: {error}");
            }
        }));
    }
}

/// Read the blocklist at `path` into `relay` every `interval`.
async fn keep_blocklist(relay: &ShareRelay, path: &std::path::Path, interval: Duration) {
    loop {
        if let Ok(blocked) = crate::files::read_blocklist(path) {
            relay.set_blocked(blocked);
        }
        switchy_async::time::sleep(interval).await;
    }
}

/// A running relay ([`Server::start`]).
pub struct Running<E: Endpoint> {
    relay: Arc<ShareRelay>,
    http: SocketAddr,
    endpoint: E,
    stop: watch::Sender<bool>,
}

impl<E: Endpoint> fmt::Debug for Running<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Running")
            .field("relay", &self.relay)
            .field("http", &self.http)
            .finish_non_exhaustive()
    }
}

impl<E: Endpoint> Running<E> {
    /// Its core: what is published, and the blocklist.
    #[must_use]
    pub const fn relay(&self) -> &Arc<ShareRelay> {
        &self.relay
    }

    /// Where the public front listens.
    #[must_use]
    pub const fn http_addr(&self) -> SocketAddr {
        self.http
    }

    /// The endpoint hosts dial.
    #[must_use]
    pub const fn endpoint(&self) -> &E {
        &self.endpoint
    }

    /// Stop: no more hosts or visitors are accepted, and closing the
    /// endpoint closes every host's connection (everything published goes
    /// offline).
    pub async fn stop(self) {
        let _ = self.stop.send(true);
        self.endpoint.close().await;
    }
}
