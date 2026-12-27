//! The server's end: lets the devices it knows reach its HTTP service.

use std::{collections::BTreeSet, net::SocketAddr, sync::Arc, time::Duration};

use async_trait::async_trait;
use switchy_async::{
    sync::watch,
    task::{JoinHandle, JoinSet},
    time::{sleep, timeout},
};
use switchy_connect::{
    Backend, Link,
    admission::{Admitted, PeerInfo, Refusal as LinkRefusal},
    forward::{Destination, ForwardLimits, Refusal, Requester, Resolver},
    node::Node,
};
use switchy_p2p::{PeerAddr, PeerId, SecretKey};
use switchy_tcp::TcpStream;

use crate::{HTTP_TARGET, PROTOCOL, UNKNOWN_DEVICE};

/// The most connections a device has at once: the app keeps some open for requests, one for
/// events, and one for each file it loads. The app's further ones wait until one of them ends.
const CONNECTIONS_PER_DEVICE: usize = 64;

/// How long to try to reach the HTTP service, which is on this machine.
const SERVICE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a removed device's connections go on: it may have asked for that over one of them, such
/// as to sign itself out, and gets the answer in this time.
const LAST_ANSWER: Duration = Duration::from_millis(500);

/// Lets devices reach this server's HTTP service directly, until it's closed or dropped.
#[derive(Debug)]
pub struct DirectServer {
    node: Arc<Node>,
    accepting: JoinHandle<()>,
}

impl DirectServer {
    /// Lets `devices`, and no others, reach the HTTP service at `service` over `network`. A device
    /// that is taken out of `devices` can't connect
    /// anymore, and loses the connections it has half a second later.
    ///
    /// Requests come to `service` from this machine, whoever sent them, so it must not trust
    /// them for that. `network` must be known to others by `key` too.
    #[must_use]
    pub fn start(
        key: SecretKey,
        network: impl Backend,
        devices: watch::Receiver<BTreeSet<PeerId>>,
        service: SocketAddr,
    ) -> Self {
        let known = devices.clone();
        let node = Arc::new(
            Node::builder(key)
                .protocol(PROTOCOL)
                .backend(network)
                .admission(move |peer: &PeerInfo| {
                    if known.borrow().contains(&peer.peer) {
                        Ok(Admitted::new())
                    } else {
                        // Anyone can try, as often as they like
                        log::debug!("Refused a direct connection from {}", peer.peer);
                        Err(LinkRefusal::new(UNKNOWN_DEVICE, "unknown device"))
                    }
                })
                .forwarding(
                    HttpService(service),
                    ForwardLimits::new().with_per_link(Some(CONNECTIONS_PER_DEVICE)),
                )
                .build(),
        );
        let accepting = switchy_async::task::spawn(accept(node.clone(), devices));
        Self { node, accepting }
    }

    /// Where devices reach this server.
    #[must_use]
    pub fn addr(&self) -> PeerAddr {
        self.node.addr()
    }

    /// Ends every device's connections, and takes no more.
    pub async fn close(&self) {
        self.accepting.abort();
        self.node.close(0, b"server closed").await;
    }
}

impl Drop for DirectServer {
    fn drop(&mut self) {
        self.accepting.abort();
    }
}

async fn accept(node: Arc<Node>, devices: watch::Receiver<BTreeSet<PeerId>>) {
    // They end with this task
    let mut links = JoinSet::new();
    while let Some(link) = node.accept().await {
        log::debug!("Direct connection from {}", link.peer());
        let node = node.clone();
        let devices = devices.clone();
        links.spawn(async move {
            switchy_async::select! {
                () = serve(&node, &link) => {}
                () = async {
                    removed(devices, link.peer()).await;
                    sleep(LAST_ANSWER).await;
                } => {
                    log::info!("Ending the direct connection from {}", link.peer());
                    link.close(UNKNOWN_DEVICE, b"unknown device");
                }
            }
        });
        while links.try_join_next().is_some() {}
    }
}

/// Serves the connections of `link` until it ends.
async fn serve(node: &Node, link: &Link) {
    // Yields only streams of other kinds
    while node.accept_stream(link).await.is_some() {}
}

/// Waits until `device` isn't one of `devices`, which it may already not be.
async fn removed(mut devices: watch::Receiver<BTreeSet<PeerId>>, device: PeerId) {
    if devices
        .wait_for(|devices| !devices.contains(&device))
        .await
        .is_err()
    {
        // Nobody can change them anymore
        std::future::pending::<()>().await;
    }
}

/// The address of the HTTP service.
struct HttpService(SocketAddr);

#[async_trait]
impl Resolver for HttpService {
    async fn resolve(&self, _requester: &Requester, target: &[u8]) -> Result<Destination, Refusal> {
        if target != HTTP_TARGET {
            return Err(Refusal::NotFound);
        }
        match timeout(SERVICE_TIMEOUT, TcpStream::connect(&self.0.to_string())).await {
            Ok(Ok(stream)) => Ok(Destination::stream(stream)),
            Ok(Err(e)) => {
                log::error!("Failed to reach the HTTP service at {}: {e}", self.0);
                Err(Refusal::Unavailable("the server isn't running".to_string()))
            }
            Err(_) => Err(Refusal::Unavailable("the server is too busy".to_string())),
        }
    }
}
