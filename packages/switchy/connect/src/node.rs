//! A node: everything an application needs to link to peers, wired in one
//! place.
//!
//! A [`Node`] is a [`Connector`] (this host's identity over its backends)
//! and a [`LinkPool`] over it (one live link per key), with the
//! [`Homes`] it is reachable through, made by a [`NodeBuilder`] from:
//!
//! * **identity**: the [`SecretKey`] peers know this host by;
//! * **backends**: endpoints bound one per home ([`NodeBuilder::bind_homes`],
//!   or with the `iroh` feature [`NodeBuilder::bind_iroh_homes`]), and any
//!   others ([`NodeBuilder::backend`]: TCP, a
//!   [`FedBackend`](crate::fed::FedBackend), one of the
//!   application's own);
//! * **routes**: a [`RoutePolicy`] and [`RoutePolicyOverrides`] from the
//!   application's configuration, preferring routes by their home's place
//!   ([`NodeBuilder::prefer_homes`]);
//! * **resumable streams** (the `resume` feature): a `ResumeConfig` and
//!   `ResumeOverrides`;
//! * **admission**: which peers may join the links it accepts
//!   ([`NodeBuilder::admission`]);
//! * **protocols**: the link protocols it serves, the first also the one
//!   [`Node::connect`] dials, and raw ones handed over as they are;
//! * **the pool's settings**: how long a peer that refused the protocol is
//!   remembered, who hears of refusals, and a hook on each dialed link;
//! * **following links**: a task per link, dialed or accepted, that follows
//!   it until it closes (with the `switchy_log` feature,
//!   [`NodeBuilder::link_log`] logs its events), spawned by
//!   [`NodeBuilder::spawner`] (`switchy_async`'s spawn by default).
//!
//! Every piece stays reachable: [`Node::connector`], [`Node::pool`] and
//! [`Node::homes`] are the ones it runs, so anything the builder does not
//! cover is a call on them.
//!
//! ```no_run
//! # async fn run(secret: switchy_p2p::SecretKey, peer: switchy_p2p::PeerAddr,
//! #     backend: switchy_connect::P2pBackend<switchy_p2p::simulator::SimEndpoint>) {
//! use switchy_connect::node::Node;
//!
//! let node = Node::builder(secret)
//!     .protocol(b"chat/1")
//!     .backend(backend)
//!     .build();
//! // One link per peer, dialed once and shared, redialed once it closes.
//! let link = node.connect(peer).await.expect("a link");
//! let (_send, _recv) = link.open_bi().await.expect("a stream");
//! // And the links peers open.
//! while let Some(link) = node.accept().await {
//!     # drop(link);
//! }
//! node.close(0, b"bye").await;
//! # }
//! ```

use std::fmt;
use std::future::Future;
use std::hash::Hash;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use switchy_p2p::{ConnectError, Endpoint, PeerAddr, PeerId, SecretKey};

use crate::admission::{Admission, Admitted, PeerInfo, Refusal};
use crate::backend::Backend;
use crate::homes::{Home, Homes};
use crate::link::{Connector, ConnectorConfig, Link};
use crate::observe::ConnectorReport;
use crate::policy::{RoutePolicy, RoutePolicyOverrides};
use crate::pool::{Dial, DialRefusal, Fallback, LinkPool, PoolError};

/// A task a [`Spawner`] runs.
pub type Task = Pin<Box<dyn Future<Output = ()> + Send + 'static>>;

/// Runs the tasks a node starts for its links (following them,
/// [`NodeBuilder::follow_links`]): on whichever runtime, under whichever
/// name or scope, the application runs such work.
pub type Spawner = Arc<dyn Fn(Task) + Send + Sync>;

/// What follows a link until it closes ([`NodeBuilder::follow_links`]).
type Follow = Arc<dyn Fn(&Link) -> Task + Send + Sync>;

/// A hook on each link the pool dials.
type OnLink<K> = Arc<dyn Fn(&K, &Link) + Send + Sync>;

/// The weight [`NodeBuilder::bind_homes`] prefers routes by their home's
/// place with, unless [`NodeBuilder::prefer_homes`] sets another.
pub const HOME_PREFERENCE: f64 = 1.0;

/// An admission the builder holds, handed to the connector as it is.
struct SharedAdmission(Arc<dyn Admission>);

#[async_trait]
impl Admission for SharedAdmission {
    async fn admit(&self, peer: &PeerInfo) -> Result<Admitted, Refusal> {
        self.0.admit(peer).await
    }
}

/// Starts a task per link, following it.
struct Follower {
    follow: Option<Follow>,
    spawner: Spawner,
}

impl Follower {
    fn watch(&self, link: &Link) {
        if let Some(follow) = &self.follow {
            (self.spawner)(follow(link));
        }
    }
}

/// The spawner a node uses unless [`NodeBuilder::spawner`] names another:
/// `switchy_async`'s, on the runtime the build selects.
fn default_spawner() -> Spawner {
    Arc::new(|task: Task| drop(switchy_async::task::spawn(task)))
}

/// Builds a [`Node`] (see the [module documentation](self)). Links are
/// kept by keys of type `K` ([`LinkPool`]); [`Node::builder`] keys them by
/// peer.
#[must_use = "a builder does nothing until it is built"]
pub struct NodeBuilder<K = PeerId> {
    secret: SecretKey,
    backends: Vec<Arc<dyn Backend>>,
    homes: Homes,
    prefer_homes: Option<f64>,
    policy: RoutePolicy,
    policy_overrides: RoutePolicyOverrides,
    #[cfg(feature = "resume")]
    resume: Option<crate::resume::ResumeConfig>,
    #[cfg(feature = "resume")]
    resume_overrides: crate::resume::ResumeOverrides,
    admission: Option<Arc<dyn Admission>>,
    protocols: Vec<Vec<u8>>,
    raw_protocols: Vec<Vec<u8>>,
    unsupported_memory: Option<Duration>,
    fallback: Option<Arc<dyn Fallback<K>>>,
    on_link: Option<OnLink<K>>,
    follow: Option<Follow>,
    spawner: Option<Spawner>,
    dial_timeout: Option<Duration>,
}

impl<K> fmt::Debug for NodeBuilder<K> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NodeBuilder")
            .field("id", &self.secret.public())
            .field(
                "backends",
                &self
                    .backends
                    .iter()
                    .map(|backend| backend.name().to_owned())
                    .collect::<Vec<_>>(),
            )
            .field("homes", &self.homes)
            .finish_non_exhaustive()
    }
}

impl<K> NodeBuilder<K>
where
    K: Eq + Hash + Clone + Send + Sync + 'static,
{
    /// A node known to peers by `secret`'s public key, with no backends,
    /// homes or protocols yet, the default route policy, and links kept
    /// by keys of type `K`.
    pub fn new(secret: SecretKey) -> Self {
        Self {
            secret,
            backends: Vec::new(),
            homes: Homes::default(),
            prefer_homes: Some(HOME_PREFERENCE),
            policy: RoutePolicy::default(),
            policy_overrides: RoutePolicyOverrides::default(),
            #[cfg(feature = "resume")]
            resume: None,
            #[cfg(feature = "resume")]
            resume_overrides: crate::resume::ResumeOverrides::default(),
            admission: None,
            protocols: Vec::new(),
            raw_protocols: Vec::new(),
            unsupported_memory: None,
            fallback: None,
            on_link: None,
            follow: None,
            spawner: None,
            dial_timeout: None,
        }
    }

    /// Its identity: the key it was made with.
    #[must_use]
    pub const fn secret(&self) -> &SecretKey {
        &self.secret
    }

    /// Reach peers through `backend` too.
    pub fn backend(mut self, backend: impl Backend) -> Self {
        self.backends.push(Arc::new(backend));
        self
    }

    /// Reach peers through each of `backends` too (shared ones, which the
    /// application keeps a handle on).
    pub fn backends(mut self, backends: impl IntoIterator<Item = Arc<dyn Backend>>) -> Self {
        self.backends.extend(backends);
        self
    }

    /// Be homed as `homes` says: links are dialed at every home's relays
    /// ([`Homes::addr`]) and prefer routes by their home's place
    /// ([`Self::prefer_homes`]). The homes' backends are added apart
    /// ([`Self::backends`], each made by [`Homes::backend`]), or bound with
    /// [`Self::bind_homes`].
    pub fn homes(mut self, homes: Homes) -> Self {
        self.homes = homes;
        self
    }

    /// Be homed as `homes` says ([`Self::homes`]), binding one endpoint per
    /// home with `bind` ([`Homes::bind`]: called with each home's index and
    /// the home, the primary first) as that home's backend.
    ///
    /// # Errors
    ///
    /// The first error `bind` returns; endpoints already bound are dropped.
    pub async fn bind_homes<E, Error, F>(
        self,
        homes: Homes,
        bind: impl FnMut(usize, &Home) -> F,
    ) -> Result<Self, Error>
    where
        E: Endpoint,
        F: Future<Output = Result<E, Error>>,
    {
        let backends = homes.bind(bind).await?;
        Ok(self.homes(homes).backends(
            backends
                .into_iter()
                .map(|backend| Arc::new(backend) as Arc<dyn Backend>),
        ))
    }

    /// Be homed as `homes` says, binding an iroh endpoint per home with
    /// this node's key ([`Self::bind_homes`]): on the home's relays only,
    /// or, for a home without relays, on iroh's default relays with address
    /// lookup. Each binds iroh's default sockets.
    ///
    /// # Errors
    ///
    /// * The first endpoint that cannot be bound (a relay URL iroh does not
    ///   accept, say)
    #[cfg(feature = "iroh")]
    pub async fn bind_iroh_homes(self, homes: Homes) -> std::io::Result<Self> {
        use switchy_p2p::iroh::{IrohConfig, IrohEndpoint, RelayMode};

        let secret = self.secret.clone();
        self.bind_homes(homes, |_, home| {
            let relay = if home.relays.is_empty() {
                RelayMode::Default
            } else {
                RelayMode::Custom {
                    urls: home.relays.clone(),
                }
            };
            let config =
                IrohConfig::new(switchy_p2p::EndpointConfig::new(secret.clone())).with_relay(relay);
            async move { IrohEndpoint::bind(&config).await }
        })
        .await
    }

    /// Prefer routes by their home's place, the primary first, with
    /// `weight` ([`Homes::prefer`], added to the policy's criteria); `None`
    /// adds no preference. [`HOME_PREFERENCE`] by default.
    pub const fn prefer_homes(mut self, weight: Option<f64>) -> Self {
        self.prefer_homes = weight;
        self
    }

    /// Choose routes as `policy` says ([`RoutePolicy::default`] unless
    /// set), with [`Self::policy_overrides`] over it.
    pub fn policy(mut self, policy: RoutePolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Override the knobs of the policy `overrides` names (from the
    /// application's configuration, say).
    pub const fn policy_overrides(mut self, overrides: RoutePolicyOverrides) -> Self {
        self.policy_overrides = overrides;
        self
    }

    /// Run resumable streams as `config` says, with
    /// [`Self::resume_overrides`] over it.
    #[cfg(feature = "resume")]
    pub fn resume(mut self, config: crate::resume::ResumeConfig) -> Self {
        self.resume = Some(config);
        self
    }

    /// Override the knobs of the resumable streams' configuration
    /// `overrides` names (over the default one when [`Self::resume`] sets
    /// none). Kinds it names that the configuration lacks are left out
    /// (`ResumeOverrides::unknown_kinds` lists them).
    #[cfg(feature = "resume")]
    pub fn resume_overrides(mut self, overrides: crate::resume::ResumeOverrides) -> Self {
        self.resume_overrides = overrides;
        self
    }

    /// Put every inbound channel to `admission` before it joins or starts
    /// a link ([`crate::admission`]).
    pub fn admission(mut self, admission: impl Admission) -> Self {
        self.admission = Some(Arc::new(admission));
        self
    }

    /// Serve links for `protocol` too. The first protocol is the one
    /// [`Node::connect`] dials.
    pub fn protocol(mut self, protocol: impl Into<Vec<u8>>) -> Self {
        self.protocols.push(protocol.into());
        self
    }

    /// Hand over connections for `protocols` as they are, from
    /// [`Connector::accept_raw`] ([`Connector::set_raw_protocols`]).
    pub fn raw_protocols(mut self, protocols: Vec<Vec<u8>>) -> Self {
        self.raw_protocols = protocols;
        self
    }

    /// Remember for `memory` that a key's peer refused the protocol, and
    /// answer so without dialing until then
    /// ([`LinkPool::with_unsupported_memory`]).
    pub const fn unsupported_memory(mut self, memory: Duration) -> Self {
        self.unsupported_memory = Some(memory);
        self
    }

    /// Tell `fallback` of every refusal of a dial ([`Fallback`]).
    pub fn fallback(mut self, fallback: impl Fallback<K>) -> Self {
        self.fallback = Some(Arc::new(fallback));
        self
    }

    /// Call `on_link` with each link the pool dials, before any caller gets
    /// it ([`LinkPool::on_link`]).
    pub fn on_link(mut self, on_link: impl Fn(&K, &Link) + Send + Sync + 'static) -> Self {
        self.on_link = Some(Arc::new(on_link));
        self
    }

    /// Follow every link, dialed ([`Node::dial`]) or accepted
    /// ([`Node::accept`], [`Node::watch`]), with the task `follow` makes for
    /// it, spawned by the [`Self::spawner`]. A link has one follower: the
    /// last one set.
    pub fn follow_links<F>(mut self, follow: impl Fn(&Link) -> F + Send + Sync + 'static) -> Self
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.follow = Some(Arc::new(move |link: &Link| Box::pin(follow(link)) as Task));
        self
    }

    /// Log every link's events as `log` says, until it closes
    /// ([`crate::logging::LinkLog::follow`], through
    /// [`Self::follow_links`]).
    #[cfg(feature = "switchy_log")]
    pub fn link_log(self, log: crate::logging::LinkLog) -> Self {
        self.follow_links(move |link| log.follow(link))
    }

    /// Spawn the tasks that follow links with `spawner` (a named task, one
    /// in a scope the application tears down) instead of `switchy_async`'s
    /// spawn.
    pub fn spawner(mut self, spawner: impl Fn(Task) + Send + Sync + 'static) -> Self {
        self.spawner = Some(Arc::new(spawner));
        self
    }

    /// Give up on a [`Node::connect`] after `timeout`.
    pub const fn dial_timeout(mut self, timeout: Duration) -> Self {
        self.dial_timeout = Some(timeout);
        self
    }

    /// The route policy its links will use: the policy, its overrides,
    /// then the homes' preference.
    #[must_use]
    pub fn route_policy(&self) -> RoutePolicy {
        let mut policy = self.policy_overrides.apply(self.policy.clone());
        if let Some(weight) = self.prefer_homes {
            policy.criteria.extend(self.homes.prefer(weight));
        }
        policy
    }

    /// The node, its connector accepting on every backend from now (so it
    /// must be built inside a `switchy_async` runtime).
    #[must_use]
    pub fn build(self) -> Node<K> {
        let policy = self.route_policy();
        let connector = Connector::new(
            ConnectorConfig {
                secret: self.secret,
                protocols: self.protocols.clone(),
                policy,
            },
            self.backends,
        );
        if !self.raw_protocols.is_empty() {
            connector.set_raw_protocols(self.raw_protocols);
        }
        #[cfg(feature = "resume")]
        if self.resume.is_some() || !self.resume_overrides.is_empty() {
            connector.set_resume(self.resume_overrides.apply(self.resume.unwrap_or_default()));
        }
        if let Some(admission) = self.admission {
            connector.set_admission(SharedAdmission(admission));
        }
        let follower = Arc::new(Follower {
            follow: self.follow,
            spawner: self.spawner.unwrap_or_else(default_spawner),
        });
        let mut pool = LinkPool::new(connector);
        if let Some(memory) = self.unsupported_memory {
            pool = pool.with_unsupported_memory(memory);
        }
        if let Some(fallback) = self.fallback {
            pool = pool.with_fallback(move |key: &K, refusal: &DialRefusal| {
                fallback.refused(key, refusal);
            });
        }
        let on_link = self.on_link;
        let following = Arc::clone(&follower);
        pool = pool.on_link(move |key: &K, link: &Link| {
            following.watch(link);
            if let Some(on_link) = &on_link {
                on_link(key, link);
            }
        });
        Node {
            pool,
            homes: self.homes,
            follower,
            protocol: self.protocols.into_iter().next(),
            dial_timeout: self.dial_timeout,
        }
    }
}

/// A connector, a pool of links over it and the homes it is reachable
/// through (see the [module documentation](self)).
pub struct Node<K = PeerId> {
    pool: LinkPool<K>,
    homes: Homes,
    follower: Arc<Follower>,
    protocol: Option<Vec<u8>>,
    dial_timeout: Option<Duration>,
}

impl<K> fmt::Debug for Node<K> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Node")
            .field("pool", &self.pool)
            .field("homes", &self.homes)
            .finish_non_exhaustive()
    }
}

impl Node {
    /// A builder of a node known to peers by `secret`'s public key, keeping
    /// one link per peer ([`NodeBuilder::new`] keys them otherwise).
    pub fn builder(secret: SecretKey) -> NodeBuilder {
        NodeBuilder::new(secret)
    }

    /// The link to `addr`'s peer, dialing one for the node's first
    /// protocol when there is none (or it closed), within the
    /// [`NodeBuilder::dial_timeout`] when set. Callers asking while it is
    /// dialed share that dial.
    ///
    /// # Errors
    ///
    /// * See [`Self::dial`]; [`PoolError::Connect`] when the node serves no
    ///   protocol to dial
    pub async fn connect(&self, addr: PeerAddr) -> Result<Link, PoolError> {
        let Some(protocol) = &self.protocol else {
            return Err(PoolError::Connect(ConnectError::dial(
                "the node has no link protocol to dial",
            )));
        };
        let mut dial = Dial::new(addr, protocol.clone());
        if let Some(timeout) = self.dial_timeout {
            dial = dial.with_timeout(timeout);
        }
        self.dial(dial.addr.id, dial).await
    }
}

impl<K> Node<K>
where
    K: Eq + Hash + Clone + Send + Sync + 'static,
{
    /// Its connector.
    #[must_use]
    pub fn connector(&self) -> &Connector {
        self.pool.connector()
    }

    /// Its pool of dialed links.
    #[must_use]
    pub const fn pool(&self) -> &LinkPool<K> {
        &self.pool
    }

    /// Its homes.
    #[must_use]
    pub const fn homes(&self) -> &Homes {
        &self.homes
    }

    /// Its identity.
    #[must_use]
    pub fn id(&self) -> PeerId {
        self.connector().id()
    }

    /// Its address, as peers should be told it: its id and every backend's
    /// hints.
    #[must_use]
    pub fn addr(&self) -> PeerAddr {
        self.connector().addr()
    }

    /// `key`'s live link, dialing `dial` when it has none (or its link
    /// closed), at every home's relays too ([`Homes::addr`]). Callers
    /// asking for `key` while it is dialed share that dial
    /// ([`LinkPool::link`]). A link it dials is followed
    /// ([`NodeBuilder::follow_links`]).
    ///
    /// # Errors
    ///
    /// * See [`LinkPool::link`]
    pub async fn dial(&self, key: K, mut dial: Dial) -> Result<Link, PoolError> {
        dial.addr = self.homes.addr(dial.addr);
        self.pool.link(key, dial).await
    }

    /// The next new link a peer opened, followed
    /// ([`NodeBuilder::follow_links`]); `None` once the node is closed.
    pub async fn accept(&self) -> Option<Link> {
        let link = self.connector().accept().await?;
        self.watch(&link);
        Some(link)
    }

    /// Follow `link` as the node follows its links
    /// ([`NodeBuilder::follow_links`]): for a link taken from the
    /// connector itself ([`Connector::accept`]), once the application keeps
    /// it.
    pub fn watch(&self, link: &Link) {
        self.follower.watch(link);
    }

    /// Everything about it now ([`Connector::report`]).
    #[must_use]
    pub fn report(&self) -> ConnectorReport {
        self.connector().report()
    }

    /// Close every link it dialed with `code` and `reason`, then the
    /// connector (and with it every link it accepted) and its backends
    /// ([`LinkPool::close`]).
    pub async fn close(&self, code: u64, reason: &[u8]) {
        self.pool.close(code, reason).await;
    }
}
