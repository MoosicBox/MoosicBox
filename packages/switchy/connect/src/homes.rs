//! Homes: one endpoint per set of relays, so a link has a route through
//! each.
//!
//! A relay serves one connection per endpoint id, so two endpoints of one
//! key can't share one. To be reachable through several relays at once, and
//! stay reachable when one goes down, a peer binds one endpoint per
//! [`Home`] (a named set of relays), all with its key. A dialing peer does
//! the same with its own key, and makes each endpoint a backend that dials
//! only through its own home's relays ([`Homes::backend`],
//! [`Homes::bind`]). A link to a peer known at several relays then has one
//! route per relay, and survives any one of them going down.
//!
//! * **Relays.** A home lists the relays its endpoint is homed on. A home
//!   with no relays finds peers some other way (address lookup, or relays
//!   its endpoint picks for itself): it dials every relay hint no other
//!   home claims ([`Homes::hints`]).
//! * **Addresses.** [`Homes::addr`] adds every home's relays to a peer's
//!   address, for a peer homed the same way.
//! * **Preference.** [`Homes::prefer`] scores routes by their home's place
//!   in the list, the primary first.
//! * **Retrying.** A plain connection (one channel, not a link) has one
//!   route. [`Homes::dial_with_retry`] dials it over the peer's address,
//!   then once more through a standby home's relay when the first dial
//!   fails for the route ([`Homes::retry`] says where).
//!
//! ```rust
//! use switchy_connect::homes::{Home, Homes};
//! use switchy_p2p::{PeerAddr, RelayHints, SecretKey};
//!
//! let homes = Homes::new([
//!     Home::new("lookup", Vec::<String>::new()),
//!     Home::new("own", ["https://relay.example"]),
//! ]);
//! // The lookup home dials every relay but the one `own` is homed on.
//! assert_eq!(
//!     homes.hints("lookup"),
//!     RelayHints::Except(vec!["https://relay.example".into()])
//! );
//! // A peer homed the same way is dialed at its own relay too.
//! let addr = homes.addr(PeerAddr::new(SecretKey::generate().public()));
//! assert_eq!(addr.relays().collect::<Vec<_>>(), ["https://relay.example"]);
//! ```

use std::fmt;

use switchy_p2p::{AddrHint, Endpoint, PeerAddr, RelayHints, same_relay};

use crate::p2p::P2pBackend;
use crate::policy::Criterion;

/// One place an endpoint is homed: a name (its backend's, in reports and
/// [`Criterion::Prefer`]) and the relays it keeps a connection to.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Home {
    /// Its name.
    pub name: String,
    /// The relays its endpoint is homed on, as URLs; empty for a home that
    /// finds peers another way.
    pub relays: Vec<String>,
}

impl Home {
    /// A home named `name` on `relays`.
    #[must_use]
    pub fn new(
        name: impl Into<String>,
        relays: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            name: name.into(),
            relays: relays.into_iter().map(Into::into).collect(),
        }
    }

    /// Whether its endpoint is homed on the relay at `url`.
    #[must_use]
    pub fn has_relay(&self, url: &str) -> bool {
        self.relays.iter().any(|relay| same_relay(relay, url))
    }
}

/// Where a peer's endpoints are homed, the primary first (see the
/// [module documentation](self)).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Homes {
    homes: Vec<Home>,
}

impl FromIterator<Home> for Homes {
    fn from_iter<I: IntoIterator<Item = Home>>(homes: I) -> Self {
        Self::new(homes)
    }
}

impl<'a> IntoIterator for &'a Homes {
    type Item = &'a Home;
    type IntoIter = std::slice::Iter<'a, Home>;

    fn into_iter(self) -> Self::IntoIter {
        self.homes.iter()
    }
}

impl Homes {
    /// `homes`, the primary first.
    #[must_use]
    pub fn new(homes: impl IntoIterator<Item = Home>) -> Self {
        Self {
            homes: homes.into_iter().collect(),
        }
    }

    /// Every home, the primary first.
    pub fn iter(&self) -> std::slice::Iter<'_, Home> {
        self.homes.iter()
    }

    /// How many homes there are.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.homes.len()
    }

    /// Whether there are none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.homes.is_empty()
    }

    /// The home named `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Home> {
        self.homes.iter().find(|home| home.name == name)
    }

    /// The primary home: the first.
    #[must_use]
    pub fn primary(&self) -> Option<&Home> {
        self.homes.first()
    }

    /// The homes after the primary.
    #[must_use]
    pub fn standby(&self) -> &[Home] {
        self.homes.get(1..).unwrap_or_default()
    }

    /// Every home's relays, in order, each once.
    #[must_use]
    pub fn relays(&self) -> Vec<&str> {
        let mut relays: Vec<&str> = Vec::new();
        for relay in self.homes.iter().flat_map(|home| &home.relays) {
            if !relays.iter().any(|known| same_relay(known, relay)) {
                relays.push(relay);
            }
        }
        relays
    }

    /// The relay hints the home named `name` dials through: its own relays,
    /// or, for a home without relays, every relay no other home claims. A
    /// name that is no home's dials every relay.
    #[must_use]
    pub fn hints(&self, name: &str) -> RelayHints {
        match self.get(name) {
            None => RelayHints::All,
            Some(home) if home.relays.is_empty() => RelayHints::Except(
                self.homes
                    .iter()
                    .filter(|other| other.name != name)
                    .flat_map(|other| other.relays.iter().cloned())
                    .collect(),
            ),
            Some(home) => RelayHints::Only(home.relays.clone()),
        }
    }

    /// `addr` with every home's relays as hints too (each relay once), for
    /// a peer homed the same way.
    #[must_use]
    pub fn addr(&self, addr: PeerAddr) -> PeerAddr {
        self.relays().into_iter().fold(addr, PeerAddr::with_relay)
    }

    /// A criterion preferring routes by their home's place, the primary
    /// first, with `weight`; `None` with fewer than two homes, where there
    /// is nothing to prefer.
    #[must_use]
    pub fn prefer(&self, weight: f64) -> Option<Criterion> {
        (self.homes.len() > 1).then(|| Criterion::Prefer {
            order: self.homes.iter().map(|home| home.name.clone()).collect(),
            weight,
        })
    }

    /// `endpoint` as the backend of the home named `name`: named after it,
    /// and dialing through its relays only ([`Self::hints`]).
    #[must_use]
    pub fn backend<E: Endpoint>(&self, name: &str, endpoint: E) -> P2pBackend<E> {
        P2pBackend::new(endpoint)
            .with_name(name)
            .with_relay_hints(self.hints(name))
    }

    /// One backend per home ([`Self::backend`]), from `endpoints` in the
    /// homes' order; extra endpoints are left out.
    #[must_use]
    pub fn backends<E: Endpoint>(
        &self,
        endpoints: impl IntoIterator<Item = E>,
    ) -> Vec<P2pBackend<E>> {
        self.homes
            .iter()
            .zip(endpoints)
            .map(|(home, endpoint)| self.backend(&home.name, endpoint))
            .collect()
    }

    /// Bind one endpoint per home with `bind` (called with each home's
    /// index and the home, the primary first; its future may not borrow
    /// the home), and make each its home's backend ([`Self::backend`]).
    ///
    /// # Errors
    ///
    /// The first error `bind` returns; endpoints already bound are dropped.
    pub async fn bind<E, Error, F>(
        &self,
        mut bind: impl FnMut(usize, &Home) -> F,
    ) -> Result<Vec<P2pBackend<E>>, Error>
    where
        E: Endpoint,
        F: Future<Output = Result<E, Error>>,
    {
        let mut backends = Vec::with_capacity(self.homes.len());
        for (index, home) in self.homes.iter().enumerate() {
            let endpoint = bind(index, home).await?;
            backends.push(self.backend(&home.name, endpoint));
        }
        Ok(backends)
    }

    /// Where to dial `addr`'s peer once more after a dial over `addr`
    /// failed for the route: the first standby home with a relay `addr`
    /// does not already name, at that relay. The retry's address keeps
    /// `addr`'s other hints, and that relay is its only relay hint. `None`
    /// when no standby home has such a relay.
    #[must_use]
    pub fn retry(&self, addr: &PeerAddr) -> Option<Retry> {
        self.standby().iter().find_map(|home| {
            let relay = home
                .relays
                .iter()
                .find(|relay| !addr.relays().any(|known| same_relay(known, relay)))?;
            let mut hints: Vec<AddrHint> = addr
                .hints
                .iter()
                .filter(|hint| !matches!(hint, AddrHint::Relay(_)))
                .cloned()
                .collect();
            hints.push(AddrHint::Relay(relay.clone()));
            Some(Retry {
                home: home.name.clone(),
                relay: relay.clone(),
                addr: PeerAddr { id: addr.id, hints },
            })
        })
    }

    /// Dial `addr` with `dial`, and when that fails, once more through a
    /// standby home ([`Self::retry`]) if `retry_if` says to. Never more than
    /// twice.
    ///
    /// `retry_if` is called only when there is a standby relay to retry
    /// through, with the first dial's error and that retry: it says
    /// whether the failure was the route's (the peer was not reached,
    /// rather than reached and refusing), and may record the retry.
    ///
    /// # Errors
    ///
    /// [`RetryError::NotRetried`] with the first error when there was no
    /// standby relay to retry through or `retry_if` declined, else
    /// [`RetryError::Retried`] with both errors.
    ///
    /// ```rust
    /// use switchy_connect::homes::{Home, Homes};
    /// use switchy_p2p::{PeerAddr, SecretKey};
    ///
    /// # switchy_p2p::simulator::simulate(1, || async {
    /// let homes = Homes::new([
    ///     Home::new("primary", ["https://a.example"]),
    ///     Home::new("standby", ["https://b.example"]),
    /// ]);
    /// let addr = PeerAddr::new(SecretKey::generate().public()).with_relay("https://a.example");
    /// let dialed = homes
    ///     .dial_with_retry(
    ///         &addr,
    ///         |error: &String, retry| {
    ///             println!("{error}; retrying through {}", retry.relay);
    ///             true
    ///         },
    ///         |addr: PeerAddr| async move {
    ///             match addr.relays().next() {
    ///                 Some("https://b.example") => Ok("reached"),
    ///                 _ => Err("the relay is down".to_owned()),
    ///             }
    ///         },
    ///     )
    ///     .await
    ///     .unwrap();
    /// assert_eq!(dialed.value, "reached");
    /// let retried = dialed.retried.unwrap();
    /// assert_eq!(retried.retry.home, "standby");
    /// assert_eq!(retried.first, "the relay is down");
    /// # });
    /// ```
    pub async fn dial_with_retry<T, E, F>(
        &self,
        addr: &PeerAddr,
        retry_if: impl FnOnce(&E, &Retry) -> bool,
        mut dial: impl FnMut(PeerAddr) -> F,
    ) -> Result<Dialed<T, E>, RetryError<E>>
    where
        F: Future<Output = Result<T, E>>,
    {
        let first = match dial(addr.clone()).await {
            Ok(value) => {
                return Ok(Dialed {
                    value,
                    retried: None,
                });
            }
            Err(error) => error,
        };
        let Some(retry) = self.retry(addr) else {
            return Err(RetryError::NotRetried(first));
        };
        if !retry_if(&first, &retry) {
            return Err(RetryError::NotRetried(first));
        }
        match dial(retry.addr.clone()).await {
            Ok(value) => Ok(Dialed {
                value,
                retried: Some(Retried { retry, first }),
            }),
            Err(error) => Err(RetryError::Retried {
                retried: Retried { retry, first },
                error,
            }),
        }
    }
}

/// A dial once more, through a standby home ([`Homes::retry`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retry {
    /// The standby home's name.
    pub home: String,
    /// The relay it dials through.
    pub relay: String,
    /// The address it dials: the first's, with `relay` as its only relay.
    pub addr: PeerAddr,
}

/// A retry that was made, with why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retried<E> {
    /// Where it dialed.
    pub retry: Retry,
    /// The first dial's error.
    pub first: E,
}

/// What [`Homes::dial_with_retry`] dialed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dialed<T, E> {
    /// The dial's outcome.
    pub value: T,
    /// The retry it took, when the first dial failed.
    pub retried: Option<Retried<E>>,
}

/// Why [`Homes::dial_with_retry`] failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetryError<E> {
    /// The first dial failed and was not retried: its error was not the
    /// route's, or no standby home had a relay to retry through.
    NotRetried(E),
    /// Both dials failed.
    Retried {
        /// The retry, with the first dial's error.
        retried: Retried<E>,
        /// The retry's error.
        error: E,
    },
}

impl<E> RetryError<E> {
    /// The last dial's error.
    #[must_use]
    pub fn into_last(self) -> E {
        match self {
            Self::NotRetried(error) | Self::Retried { error, .. } => error,
        }
    }
}

impl<E: fmt::Display> fmt::Display for RetryError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRetried(error) => error.fmt(formatter),
            Self::Retried { retried, error } => write!(
                formatter,
                "{error} (through the {} relay {}, after the first route failed: {})",
                retried.retry.home, retried.retry.relay, retried.first
            ),
        }
    }
}

/// Its `Display` names the last error (and the first, when retried), so
/// its source is the last error's.
impl<E: std::error::Error + 'static> std::error::Error for RetryError<E> {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotRetried(error) | Self::Retried { error, .. } => error.source(),
        }
    }
}
