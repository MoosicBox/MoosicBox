//! The relay's core: hosts' connections, the slugs they published, and
//! visitors' streams opened by slug.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use switchy_connect::Session;
use switchy_connect::backend::{BoxRecvStream, BoxSendStream};
use switchy_connect::forward::{Forwarded, Refusal};
use switchy_connect::node::{Spawner, Task};
use switchy_connect::p2p::P2pSession;
use switchy_connect::publish::{Answer, PublishConfig, Request, decode_secret};
use switchy_p2p::{Endpoint, Incoming as _, PeerId};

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
            Self::TooMany => {
                formatter.write_str("this host shares as many apps as the relay allows")
            }
        }
    }
}

impl std::error::Error for PublishRefusal {}

/// A published slug: which host made it, on which connection.
struct Share {
    host: PeerId,
    session: Arc<dyn Session>,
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
    shares: Mutex<BTreeMap<String, Share>>,
    blocked: Mutex<BTreeSet<PeerId>>,
}

impl fmt::Debug for ShareRelay {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ShareRelay")
            .field("links", &self.links)
            .field("shares", &self.len())
            .finish_non_exhaustive()
    }
}

impl ShareRelay {
    /// A relay writing links as `links` says, speaking as `config` says.
    #[must_use]
    pub fn new(links: PublicBase, config: PublishConfig) -> Arc<Self> {
        Arc::new(Self {
            config,
            links,
            shares: Mutex::default(),
            blocked: Mutex::default(),
        })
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

    fn shares(&self) -> MutexGuard<'_, BTreeMap<String, Share>> {
        self.shares.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn blocked(&self) -> MutexGuard<'_, BTreeSet<PeerId>> {
        self.blocked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// How many slugs are published.
    #[must_use]
    pub fn len(&self) -> usize {
        self.shares().len()
    }

    /// Whether no slug is published.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.shares().is_empty()
    }

    /// Refuse the publishes of `hosts` from now on (an abuse report's
    /// answer), and take what they published offline.
    pub fn set_blocked(&self, hosts: BTreeSet<PeerId>) {
        self.shares()
            .retain(|_, share| !hosts.contains(&share.host));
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
            Request::Publish { name, secret } => match self.publish(session, &name, &secret) {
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
        let slug = slugs.slug(name, &host, &secret);
        let mut shares = self.shares();
        let hosted = shares.values().filter(|share| share.host == host).count();
        if !shares.contains_key(&slug) && hosted >= self.config.max_per_host {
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
        log::info!("share relay: {host} published {slug}");
        let url = self.links.url(&slug);
        Ok((slug, url))
    }

    /// Withdraw `slug` when `host` published it; anyone else's is left.
    fn withdraw(&self, host: &PeerId, slug: &str) {
        let mut shares = self.shares();
        if shares.get(slug).is_some_and(|share| &share.host == host) {
            shares.remove(slug);
        }
    }

    /// Serve one host's connection: answer its control stream (the first
    /// stream it opens) until the stream ends or carries something
    /// unreadable, then take every slug published on the connection
    /// offline and close it with [`PublishConfig::close_code`].
    pub async fn serve_host(self: Arc<Self>, session: Arc<dyn Session>) {
        if let Ok((mut send, mut recv)) = session.accept_bi().await {
            self.control(&session, &mut send, &mut recv).await;
        }
        self.shares()
            .retain(|_, share| !Arc::ptr_eq(&share.session, &session));
        session.close(self.config.close_code, &self.config.close_reason);
    }

    async fn control(
        &self,
        session: &Arc<dyn Session>,
        send: &mut BoxSendStream,
        recv: &mut BoxRecvStream,
    ) {
        while let Ok(Some(request)) = self.config.read_message::<_, Request>(recv).await {
            let answer = self.answer(session, request);
            if self.config.write_message(send, &answer).await.is_err() {
                break;
            }
        }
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
            log::info!("share relay: a visit to {slug} was refused: {refusal}");
        }
        opened
    }
}

/// A spawner running tasks on `switchy_async`'s runtime.
pub fn default_spawner() -> Spawner {
    Arc::new(|task: Task| drop(switchy_async::task::spawn(task)))
}

/// Accept hosts on `endpoint` (bound for [`PublishConfig::protocol`]) until
/// it closes, serving each on `relay` in a task `spawner` runs (the default
/// spawns on `switchy_async`'s runtime).
///
/// A failed handshake ends that host's attempt, not the loop.
pub async fn accept_hosts<E: Endpoint>(
    endpoint: &E,
    relay: &Arc<ShareRelay>,
    spawner: Option<&Spawner>,
) {
    let fallback = default_spawner();
    let spawner = spawner.unwrap_or(&fallback);
    while let Some(incoming) = endpoint.accept().await {
        let relay = Arc::clone(relay);
        spawner(Box::pin(async move {
            match incoming.accept().await {
                Ok(connection) => {
                    let session: Arc<dyn Session> = Arc::new(P2pSession::new(connection));
                    let host = session.peer();
                    log::info!("share relay: {host} connected");
                    relay.serve_host(session).await;
                    log::info!("share relay: {host} is gone");
                }
                Err(error) => log::info!("share relay: a host's handshake failed: {error}"),
            }
        }));
    }
    log::warn!("share relay: the endpoint closed");
}
