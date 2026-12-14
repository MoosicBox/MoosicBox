//! The relay's core: hosts' connections, the slugs they published, and
//! visitors' streams opened by slug.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use switchy_async::time::Instant;
use switchy_connect::Session;
use switchy_connect::backend::{BoxRecvStream, BoxSendStream};
use switchy_connect::forward::{Forwarded, Refusal};
use switchy_connect::node::{Spawner, Task};
use switchy_connect::p2p::P2pSession;
use switchy_connect::publish::{Answer, PublishConfig, Request, decode_secret};
use switchy_p2p::{Endpoint, Incoming as _, IncomingAddr, PeerId, TransportLimits};

use crate::links::PublicBase;

/// Why a relay refused a publish. Its text is what the host is answered
/// with.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PublishRefusal {
    /// The host is on the relay's blocklist ([`ShareRelay::set_blocked`]).
    Blocked,
    /// The name is not one the slug scheme takes; `max` is its longest.
    InvalidName {
        /// The longest name ([`switchy_connect::publish::SlugScheme::max_name`]).
        max: usize,
    },
    /// The secret is not `2 * SECRET_LEN` hex digits.
    InvalidSecret,
    /// The token length asked for is shorter than the scheme's, or makes a
    /// slug longer than one DNS label
    /// ([`SlugScheme::valid_token_len`](switchy_connect::publish::SlugScheme::valid_token_len)).
    InvalidTokenLen,
    /// Another host published this slug, with a long token (see
    /// [Long tokens](switchy_connect::publish#long-tokens)): it stays theirs.
    Taken,
    /// The host has published as many slugs as the relay allows
    /// ([`PublishConfig::max_per_host`]).
    TooMany,
}

impl fmt::Display for PublishRefusal {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Blocked => formatter.write_str("this relay doesn't carry this machine's shares"),
            Self::InvalidName { max } => write!(
                formatter,
                "an app name is 1 to {max} lowercase letters, digits and hyphens"
            ),
            Self::InvalidSecret => formatter.write_str("a share secret is 32 hex digits"),
            Self::InvalidTokenLen => {
                formatter.write_str("that token length makes no valid link for this name")
            }
            Self::Taken => formatter.write_str("another machine shares at that link"),
            Self::TooMany => {
                formatter.write_str("this host shares as many apps as the relay allows")
            }
        }
    }
}

impl std::error::Error for PublishRefusal {}

/// [`HostLimits::max_hosts`] by default.
pub const DEFAULT_MAX_HOSTS: usize = 10_000;
/// [`HostLimits::max_hosts_per_ip`] by default.
pub const DEFAULT_MAX_HOSTS_PER_IP: usize = 64;
/// [`HostLimits::handshake_timeout`] by default.
pub const DEFAULT_HOST_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// [`HostLimits::control_timeout`] by default.
pub const DEFAULT_CONTROL_TIMEOUT: Duration = Duration::from_secs(60);
/// [`HostLimits::control_burst`] by default.
pub const DEFAULT_CONTROL_BURST: u32 = 64;
/// [`HostLimits::control_per_second`] by default.
pub const DEFAULT_CONTROL_PER_SECOND: u32 = 8;

/// How a relay bounds hosts' connections (see [`ShareRelay::with_limits`]).
///
/// One host has one live connection: a newer one from the same key
/// replaces the older (which closes, taking what was published on it
/// offline), so a host that reconnects is never refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct HostLimits {
    /// Hosts' connections at most, handshakes included; one past it is
    /// refused ([`accept_hosts`]).
    pub max_hosts: usize,
    /// Hosts' connections at most from one IP address (connections that
    /// arrive directly; relayed ones count toward [`Self::max_hosts`]
    /// alone).
    pub max_hosts_per_ip: usize,
    /// How long a host's handshake may take ([`accept_hosts`]).
    pub handshake_timeout: Duration,
    /// How long a host has, once connected, to open its control stream.
    pub control_timeout: Duration,
    /// Control requests a host may send in a burst; past it, its requests
    /// are answered at [`Self::control_per_second`].
    pub control_burst: u32,
    /// Control requests per second a host is answered at once its burst is
    /// spent.
    pub control_per_second: u32,
}

impl Default for HostLimits {
    fn default() -> Self {
        Self {
            max_hosts: DEFAULT_MAX_HOSTS,
            max_hosts_per_ip: DEFAULT_MAX_HOSTS_PER_IP,
            handshake_timeout: DEFAULT_HOST_HANDSHAKE_TIMEOUT,
            control_timeout: DEFAULT_CONTROL_TIMEOUT,
            control_burst: DEFAULT_CONTROL_BURST,
            control_per_second: DEFAULT_CONTROL_PER_SECOND,
        }
    }
}

impl HostLimits {
    /// The defaults: [`DEFAULT_MAX_HOSTS`], [`DEFAULT_MAX_HOSTS_PER_IP`],
    /// [`DEFAULT_HOST_HANDSHAKE_TIMEOUT`], [`DEFAULT_CONTROL_TIMEOUT`],
    /// [`DEFAULT_CONTROL_BURST`] and [`DEFAULT_CONTROL_PER_SECOND`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// At most `max` hosts' connections at once.
    #[must_use]
    pub const fn with_max_hosts(mut self, max: usize) -> Self {
        self.max_hosts = max;
        self
    }

    /// At most `max` hosts' connections from one IP address.
    #[must_use]
    pub const fn with_max_hosts_per_ip(mut self, max: usize) -> Self {
        self.max_hosts_per_ip = max;
        self
    }

    /// Hosts' handshakes within `timeout`.
    #[must_use]
    pub const fn with_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.handshake_timeout = timeout;
        self
    }

    /// Control streams opened within `timeout` of connecting.
    #[must_use]
    pub const fn with_control_timeout(mut self, timeout: Duration) -> Self {
        self.control_timeout = timeout;
        self
    }

    /// Control requests answered `burst` at once, then `per_second`.
    #[must_use]
    pub const fn with_control_rate(mut self, burst: u32, per_second: u32) -> Self {
        self.control_burst = burst;
        self.control_per_second = per_second;
        self
    }
}

/// The transport limits a relay's endpoint should accept hosts with.
///
/// A host opens one stream (its control stream) and the relay opens the
/// rest, so a host may have only a few open at once, and no
/// unidirectional ones. Set them as the endpoint's
/// [`EndpointConfig::limits`](switchy_p2p::EndpointConfig::limits).
#[must_use]
pub fn host_transport_limits() -> TransportLimits {
    TransportLimits {
        max_concurrent_bidi_streams: Some(4),
        max_concurrent_uni_streams: Some(0),
        ..TransportLimits::default()
    }
}

/// A published slug: which host made it, on which connection.
struct Share {
    host: PeerId,
    session: Arc<dyn Session>,
}

/// The published slugs, with how many each host has.
#[derive(Default)]
struct Table {
    shares: BTreeMap<String, Share>,
    per_host: BTreeMap<PeerId, usize>,
}

impl Table {
    fn hosted(&self, host: &PeerId) -> usize {
        self.per_host.get(host).copied().unwrap_or(0)
    }

    fn insert(&mut self, slug: String, share: Share) {
        *self.per_host.entry(share.host).or_default() += 1;
        if let Some(old) = self.shares.insert(slug, share) {
            self.forget(&old.host);
        }
    }

    fn remove(&mut self, slug: &str) {
        if let Some(old) = self.shares.remove(slug) {
            self.forget(&old.host);
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&Share) -> bool) {
        let per_host = &mut self.per_host;
        self.shares.retain(|_, share| {
            let kept = keep(share);
            if !kept && let Some(count) = per_host.get_mut(&share.host) {
                *count -= 1;
                if *count == 0 {
                    per_host.remove(&share.host);
                }
            }
            kept
        });
    }

    fn forget(&mut self, host: &PeerId) {
        if let Some(count) = self.per_host.get_mut(host) {
            *count -= 1;
            if *count == 0 {
                self.per_host.remove(host);
            }
        }
    }
}

/// `slug` as logs show it: its name, not its token (the token is what
/// makes a link unguessable).
fn redacted(slug: &str) -> String {
    slug.rsplit_once('-')
        .map_or_else(|| "…".to_owned(), |(name, _)| format!("{name}-…"))
}

/// A token bucket for one host's control requests.
struct ControlRate {
    /// Millionths of a request.
    micro_tokens: u64,
    at: Instant,
    burst: u64,
    per_second: u64,
}

impl ControlRate {
    const WHOLE: u64 = 1_000_000;

    fn new(limits: &HostLimits) -> Self {
        let burst = u64::from(limits.control_burst.max(1));
        Self {
            micro_tokens: burst * Self::WHOLE,
            at: Instant::now(),
            burst,
            per_second: u64::from(limits.control_per_second.max(1)),
        }
    }

    /// Wait until one more request may be answered, and take it.
    async fn take(&mut self) {
        loop {
            let now = Instant::now();
            let elapsed = u64::try_from(now.saturating_duration_since(self.at).as_micros())
                .unwrap_or(u64::MAX);
            self.at = now;
            self.micro_tokens = elapsed
                .saturating_mul(self.per_second)
                .saturating_add(self.micro_tokens)
                .min(self.burst * Self::WHOLE);
            if self.micro_tokens >= Self::WHOLE {
                self.micro_tokens -= Self::WHOLE;
                return;
            }
            let missing = Self::WHOLE - self.micro_tokens;
            let wait = Duration::from_micros(missing.div_ceil(self.per_second));
            switchy_async::time::sleep(wait).await;
        }
    }
}

/// A relay's slugs: which host's connection serves each.
///
/// Hosts connect for [`PublishConfig::protocol`]; [`Self::serve_host`]
/// answers each one's control stream (checking every publish's slug,
/// name, secret and quota, and the blocklist) until it closes, and then
/// takes its slugs offline. [`Self::open`] opens a visitor's stream to a
/// slug on its host's connection. The relay never lists what it carries.
pub struct ShareRelay {
    config: PublishConfig,
    links: PublicBase,
    limits: HostLimits,
    shares: Mutex<Table>,
    blocked: Mutex<BTreeSet<PeerId>>,
    /// Each host's live connection.
    live: Mutex<BTreeMap<PeerId, Arc<dyn Session>>>,
    /// Hosts' connections now, and how many from each IP address.
    connections: Mutex<(usize, BTreeMap<IpAddr, usize>)>,
}

impl fmt::Debug for ShareRelay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ShareRelay")
            .field("links", &self.links)
            .field("limits", &self.limits)
            .field("shares", &self.len())
            .finish_non_exhaustive()
    }
}

impl ShareRelay {
    /// A relay writing links as `links` says, speaking as `config` says,
    /// within the default [`HostLimits`].
    #[must_use]
    pub fn new(links: PublicBase, config: PublishConfig) -> Arc<Self> {
        Self::with_limits(links, config, HostLimits::default())
    }

    /// [`Self::new`], bounding hosts' connections with `limits`.
    #[must_use]
    pub fn with_limits(links: PublicBase, config: PublishConfig, limits: HostLimits) -> Arc<Self> {
        Arc::new(Self {
            config,
            links,
            limits,
            shares: Mutex::default(),
            blocked: Mutex::default(),
            live: Mutex::default(),
            connections: Mutex::default(),
        })
    }

    /// How it bounds hosts' connections.
    #[must_use]
    pub const fn limits(&self) -> &HostLimits {
        &self.limits
    }

    /// How its links are written.
    #[must_use]
    pub const fn links(&self) -> &PublicBase {
        &self.links
    }

    /// How it speaks to hosts.
    #[must_use]
    pub const fn config(&self) -> &PublishConfig {
        &self.config
    }

    fn shares(&self) -> MutexGuard<'_, Table> {
        self.shares.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn live(&self) -> MutexGuard<'_, BTreeMap<PeerId, Arc<dyn Session>>> {
        self.live.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn blocked(&self) -> MutexGuard<'_, BTreeSet<PeerId>> {
        self.blocked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many slugs are published.
    #[must_use]
    pub fn len(&self) -> usize {
        self.shares().shares.len()
    }

    /// Whether no slug is published.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shares().shares.is_empty()
    }

    /// Refuse the publishes of `hosts` from now on (an abuse report's
    /// answer), and take what they published offline.
    pub fn set_blocked(&self, hosts: BTreeSet<PeerId>) {
        self.shares().retain(|share| !hosts.contains(&share.host));
        *self.blocked() = hosts;
    }

    /// Whether `host` is blocked.
    #[must_use]
    pub fn is_blocked(&self, host: &PeerId) -> bool {
        self.blocked().contains(host)
    }

    /// Answer `request` from the host on `session`: publish (checking the
    /// blocklist, the name, the secret and the host's quota) or withdraw.
    ///
    /// [`Self::serve_host`] answers every request of a host's control
    /// stream with it; an application running its own control loop may
    /// too.
    pub fn answer(&self, session: &Arc<dyn Session>, request: Request) -> Answer {
        match request {
            Request::Publish {
                name,
                secret,
                token_len,
            } => match self.publish(session, &name, &secret, token_len) {
                Ok((slug, url)) => Answer::Published { slug, url },
                Err(refusal) => Answer::Refused {
                    reason: refusal.to_string(),
                },
            },
            Request::Withdraw { slug } => {
                self.withdraw(&session.peer(), &slug);
                Answer::Withdrawn
            }
        }
    }

    fn publish(
        &self,
        session: &Arc<dyn Session>,
        name: &str,
        secret: &str,
        token_len: Option<usize>,
    ) -> Result<(String, String), PublishRefusal> {
        let host = session.peer();
        if self.is_blocked(&host) {
            return Err(PublishRefusal::Blocked);
        }
        let slugs = &self.config.slugs;
        if !slugs.valid_name(name) {
            return Err(PublishRefusal::InvalidName {
                max: slugs.max_name,
            });
        }
        let secret = decode_secret(secret).ok_or(PublishRefusal::InvalidSecret)?;
        let token_len = token_len.unwrap_or(slugs.token_len);
        if !slugs.valid_token_len(name, token_len) {
            return Err(PublishRefusal::InvalidTokenLen);
        }
        let slug = slugs.slug_with_token_len(name, &host, &secret, token_len);
        let mut shares = self.shares();
        if let Some(other) = shares
            .shares
            .get(&slug)
            .map(|share| share.host)
            .filter(|other| *other != host)
        {
            // Two hosts making one slug: one found the other's by search.
            // A long token's slug stays its maker's; a short one goes to
            // the newest publish, as it always has (refusing would let a
            // host that found a slug first keep it from its maker).
            if token_len > slugs.token_len {
                drop(shares);
                log::warn!(
                    "share relay: {host} tried to publish {} over {other}'s",
                    redacted(&slug)
                );
                return Err(PublishRefusal::Taken);
            }
            log::warn!(
                "share relay: {host} published {} over {other}'s",
                redacted(&slug)
            );
        }
        if !shares.shares.contains_key(&slug) && shares.hosted(&host) >= self.config.max_per_host {
            return Err(PublishRefusal::TooMany);
        }
        shares.insert(
            slug.clone(),
            Share {
                host,
                session: Arc::clone(session),
            },
        );
        drop(shares);
        log::debug!("share relay: {host} published {}", redacted(&slug));
        let url = self.links.url(&slug);
        Ok((slug, url))
    }

    /// Withdraw `slug` when `host` published it; anyone else's is left.
    fn withdraw(&self, host: &PeerId, slug: &str) {
        let mut shares = self.shares();
        if shares
            .shares
            .get(slug)
            .is_some_and(|share| &share.host == host)
        {
            shares.remove(slug);
        }
    }

    /// Serve one host's connection: answer its control stream (the first
    /// stream it opens, within [`HostLimits::control_timeout`]) until the
    /// stream ends or carries something unreadable, then take every slug
    /// published on the connection offline and close it with
    /// [`PublishConfig::close_code`].
    ///
    /// A host has one live connection: serving a newer one closes the
    /// older. Control requests are answered at most as fast as
    /// [`HostLimits::control_burst`] and
    /// [`HostLimits::control_per_second`] allow.
    pub async fn serve_host(self: Arc<Self>, session: Arc<dyn Session>) {
        let host = session.peer();
        let replaced = self.live().insert(host, Arc::clone(&session));
        if let Some(replaced) = replaced
            && !Arc::ptr_eq(&replaced, &session)
        {
            log::debug!("share relay: {host} connected again; its older connection closes");
            replaced.close(self.config.close_code, &self.config.close_reason);
        }
        let control =
            switchy_async::time::timeout(self.limits.control_timeout, session.accept_bi()).await;
        if let Ok(Ok((mut send, mut recv))) = control {
            self.control(&session, &mut send, &mut recv).await;
        }
        self.shares()
            .retain(|share| !Arc::ptr_eq(&share.session, &session));
        {
            let mut live = self.live();
            if live
                .get(&host)
                .is_some_and(|current| Arc::ptr_eq(current, &session))
            {
                live.remove(&host);
            }
        }
        session.close(self.config.close_code, &self.config.close_reason);
    }

    async fn control(
        &self,
        session: &Arc<dyn Session>,
        send: &mut BoxSendStream,
        recv: &mut BoxRecvStream,
    ) {
        let mut rate = ControlRate::new(&self.limits);
        while let Ok(Some(request)) = self.config.read_message::<_, Request>(recv).await {
            rate.take().await;
            let answer = self.answer(session, request);
            if self.config.write_message(send, &answer).await.is_err() {
                break;
            }
        }
    }

    /// Count a host's connection from `from`, unless the relay has as many
    /// as it takes.
    fn admit(self: &Arc<Self>, from: &IncomingAddr) -> Option<HostSlot> {
        let ip = match from {
            IncomingAddr::Direct(address) => Some(address.ip()),
            _ => None,
        };
        let mut connections = self
            .connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (total, per_ip) = &mut *connections;
        if *total >= self.limits.max_hosts {
            return None;
        }
        if let Some(ip) = ip {
            let count = per_ip.entry(ip).or_default();
            if *count >= self.limits.max_hosts_per_ip {
                if *count == 0 {
                    per_ip.remove(&ip);
                }
                return None;
            }
            *count += 1;
        }
        *total += 1;
        drop(connections);
        Some(HostSlot {
            relay: Arc::clone(self),
            ip,
        })
    }

    /// Open a visitor's stream to `slug`: a forward request for it on its
    /// host's connection, answered by the host within
    /// [`PublishConfig::open_timeout`].
    ///
    /// # Errors
    ///
    /// * [`Refusal::NotFound`]: no connected host published `slug`
    /// * The host's own refusal, as it answered
    /// * [`Refusal::Unavailable`]: the host's connection failed (`the host
    ///   is offline (...)`) or it did not answer in time (`the host did not
    ///   answer in time`)
    pub async fn open(&self, slug: &str) -> Result<Forwarded, Refusal> {
        let session = self
            .shares()
            .shares
            .get(slug)
            .map(|share| Arc::clone(&share.session))
            .ok_or(Refusal::NotFound)?;
        let asked = async {
            let (send, recv) = session.open_bi().await.map_err(|reason| {
                std::io::Error::new(
                    std::io::ErrorKind::ConnectionAborted,
                    format!("open a forward stream: {reason}"),
                )
            })?;
            switchy_connect::forward::request(
                switchy_async::io::join(recv, send),
                slug.as_bytes(),
                &self.config.forward,
            )
            .await
        };
        let opened = match switchy_async::time::timeout(self.config.open_timeout, asked).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(error)) => Err(Refusal::Unavailable(format!(
                "the host is offline ({error})"
            ))),
            Err(_) => Err(Refusal::Unavailable(
                "the host did not answer in time".to_owned(),
            )),
        };
        if let Err(refusal) = &opened {
            log::info!(
                "share relay: a visit to {} was refused: {refusal}",
                redacted(slug)
            );
        }
        opened
    }
}

/// A spawner running tasks on `switchy_async`'s runtime.
pub fn default_spawner() -> Spawner {
    Arc::new(|task: Task| drop(switchy_async::task::spawn(task)))
}

/// A host's connection counted against [`HostLimits`] until dropped.
struct HostSlot {
    relay: Arc<ShareRelay>,
    ip: Option<IpAddr>,
}

impl Drop for HostSlot {
    fn drop(&mut self) {
        let mut connections = self
            .relay
            .connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let (total, per_ip) = &mut *connections;
        *total = total.saturating_sub(1);
        if let Some(ip) = self.ip
            && let Some(count) = per_ip.get_mut(&ip)
        {
            *count -= 1;
            if *count == 0 {
                per_ip.remove(&ip);
            }
        }
        drop(connections);
    }
}

/// Accept hosts on `endpoint` (bound for [`PublishConfig::protocol`], with
/// [`host_transport_limits`]) until it closes, serving each on `relay` in a
/// task `spawner` runs (the default spawns on `switchy_async`'s runtime).
///
/// A failed handshake ends that host's attempt, not the loop. Hosts past
/// [`HostLimits::max_hosts`] (or [`HostLimits::max_hosts_per_ip`]) are
/// refused, and a handshake gets [`HostLimits::handshake_timeout`].
pub async fn accept_hosts<E: Endpoint>(
    endpoint: &E,
    relay: &Arc<ShareRelay>,
    spawner: Option<&Spawner>,
) {
    let fallback = default_spawner();
    let spawner = spawner.unwrap_or(&fallback);
    while let Some(incoming) = endpoint.accept().await {
        let Some(slot) = relay.admit(&incoming.remote()) else {
            log::debug!("share relay: refused a host: too many connections");
            incoming.refuse_with("too many hosts");
            continue;
        };
        let relay = Arc::clone(relay);
        spawner(Box::pin(async move {
            let _slot = slot;
            let handshake = relay.limits.handshake_timeout;
            match switchy_async::time::timeout(handshake, incoming.accept()).await {
                Ok(Ok(connection)) => {
                    let session: Arc<dyn Session> = Arc::new(P2pSession::new(connection));
                    let host = session.peer();
                    log::info!("share relay: {host} connected");
                    relay.serve_host(session).await;
                    log::info!("share relay: {host} is gone");
                }
                Ok(Err(error)) => log::info!("share relay: a host's handshake failed: {error}"),
                Err(_) => log::info!("share relay: a host's handshake timed out"),
            }
        }));
    }
    log::warn!("share relay: the endpoint closed");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_name_slugs_without_their_tokens() {
        assert_eq!(redacted("api-abcdefghijkl"), "api-…");
        assert_eq!(redacted("my-app-abcdefghijkl"), "my-app-…");
        assert_eq!(redacted("plain"), "…");
    }
}
