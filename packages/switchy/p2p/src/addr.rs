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
