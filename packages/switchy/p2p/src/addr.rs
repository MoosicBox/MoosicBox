//! Where a peer may be reached.

use std::fmt;
use std::net::SocketAddr;

use crate::identity::PeerId;

/// A peer and hints for where to reach it.
///
/// The identity is what a connection proves; the hints only help a backend
/// find the peer, and a backend may find it without them (address lookup) or
/// ignore hints it does not use.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PeerAddr {
    /// Who the peer is.
    pub id: PeerId,
    /// Where it may be, in no particular order.
    pub hints: Vec<AddrHint>,
}

impl PeerAddr {
    /// A peer with no hints.
    #[must_use]
    pub const fn new(id: PeerId) -> Self {
        Self {
            id,
            hints: Vec::new(),
        }
    }

    /// This address with one more hint.
    #[must_use]
    pub fn with_hint(mut self, hint: AddrHint) -> Self {
        if !self.hints.contains(&hint) {
            self.hints.push(hint);
        }
        self
    }

    /// This address with one more relay hint, unless it already names that
    /// relay ([`same_relay`]).
    #[must_use]
    pub fn with_relay(mut self, url: impl Into<String>) -> Self {
        let url = url.into();
        if !self.relays().any(|known| same_relay(known, &url)) {
            self.hints.push(AddrHint::Relay(url));
        }
        self
    }

    /// This address with only the relay hints `relays` lets through (every
    /// other hint stays).
    #[must_use]
    pub fn with_relays_from(&self, relays: &RelayHints) -> Self {
        let hints = self
            .hints
            .iter()
            .filter(|hint| match hint {
                AddrHint::Relay(url) => relays.allows(url),
                _ => true,
            })
            .cloned()
            .collect();
        Self { id: self.id, hints }
    }

    /// The direct socket addresses among the hints.
    pub fn direct(&self) -> impl Iterator<Item = SocketAddr> + '_ {
        self.hints.iter().filter_map(|hint| match hint {
            AddrHint::Direct(addr) => Some(*addr),
            _ => None,
        })
    }

    /// The relay URLs among the hints.
    pub fn relays(&self) -> impl Iterator<Item = &str> + '_ {
        self.hints.iter().filter_map(|hint| match hint {
            AddrHint::Relay(url) => Some(url.as_str()),
            _ => None,
        })
    }
}

/// Whether two relay URLs name one relay. They are compared as origins, so
/// `https://relay.example` and `https://relay.example/` are the same relay.
#[must_use]
pub fn same_relay(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

/// Which relay hints of an address a dial may use.
///
/// An endpoint homed on some relays reaches a peer best through those, and
/// leaves relays another endpoint is homed on to that one (a relay serves
/// one connection per endpoint id, so endpoints of one key never share a
/// relay). Relays are compared with [`same_relay`].
///
/// ```rust
/// use switchy_p2p::{AddrHint, PeerAddr, RelayHints, SecretKey};
///
/// let addr = PeerAddr::new(SecretKey::generate().public())
///     .with_relay("https://a.example")
///     .with_relay("https://b.example");
/// let only_a = addr.with_relays_from(&RelayHints::Only(vec!["https://a.example/".into()]));
/// assert_eq!(only_a.relays().collect::<Vec<_>>(), ["https://a.example"]);
/// let not_a = addr.with_relays_from(&RelayHints::Except(vec!["https://a.example".into()]));
/// assert_eq!(not_a.relays().collect::<Vec<_>>(), ["https://b.example"]);
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(
    feature = "serde",
    serde(tag = "kind", content = "relays", rename_all = "snake_case")
)]
pub enum RelayHints {
    /// Every relay hint.
    #[default]
    All,
    /// Only these relays.
    Only(Vec<String>),
    /// Every relay but these.
    Except(Vec<String>),
}

impl RelayHints {
    /// Whether a dial may use the relay at `url`.
    #[must_use]
    pub fn allows(&self, url: &str) -> bool {
        match self {
            Self::All => true,
            Self::Only(relays) => relays.iter().any(|relay| same_relay(relay, url)),
            Self::Except(relays) => !relays.iter().any(|relay| same_relay(relay, url)),
        }
    }
}

/// One hint for where a peer may be reached.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum AddrHint {
    /// A socket address the peer may answer on directly.
    Direct(SocketAddr),
    /// A relay (by URL) the peer may be reached through.
    Relay(String),
    /// A hint for some other mechanism, named by `scheme` (a backend's own
    /// addressing: a simulated node's name, a cluster, a Bluetooth address).
    Other {
        /// Which mechanism the value is for.
        scheme: String,
        /// The mechanism's address.
        value: String,
    },
}

impl fmt::Display for AddrHint {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Direct(addr) => write!(formatter, "{addr}"),
            Self::Relay(url) => write!(formatter, "relay {url}"),
            Self::Other { scheme, value } => write!(formatter, "{scheme}:{value}"),
        }
    }
}

/// Where an incoming connection arrived from, before it is accepted.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub enum IncomingAddr {
    /// A direct socket address.
    Direct(SocketAddr),
    /// Through a relay, from this peer (relays name the sender).
    Relayed {
        /// The peer the relay says sent it.
        peer: PeerId,
    },
    /// Some other mechanism.
    Other {
        /// A description, for logs.
        description: String,
    },
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::identity::SecretKey;

    #[test]
    fn a_relay_is_hinted_once_whatever_its_trailing_slash() {
        let addr = PeerAddr::new(SecretKey::generate().public())
            .with_relay("https://a.example")
            .with_relay("https://a.example/")
            .with_relay("https://b.example/");
        assert_eq!(
            addr.relays().collect::<Vec<_>>(),
            ["https://a.example", "https://b.example/"]
        );
        assert!(same_relay("https://b.example", "https://b.example/"));
        assert!(!same_relay("https://b.example", "https://c.example"));
    }

    #[test]
    fn relay_hints_keep_every_other_hint() {
        let direct = AddrHint::Direct(SocketAddr::from((Ipv4Addr::LOCALHOST, 1)));
        let other = AddrHint::Other {
            scheme: "sim".to_owned(),
            value: "node".to_owned(),
        };
        let addr = PeerAddr::new(SecretKey::generate().public())
            .with_hint(direct.clone())
            .with_relay("https://a.example")
            .with_hint(other.clone());
        let none = addr.with_relays_from(&RelayHints::Only(Vec::new()));
        assert_eq!(none.hints, [direct, other]);
        assert_eq!(addr.with_relays_from(&RelayHints::All), addr);
        assert_eq!(
            addr.with_relays_from(&RelayHints::Except(vec!["https://b.example".to_owned()])),
            addr
        );
    }
}
