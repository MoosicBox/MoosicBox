//! Relay policy: which relays an application's endpoints use, chosen in
//! code or configuration, and the homes they are bound on.
//!
//! A [`RelayPolicy`] is the choice, between:
//!
//! * [`RelayPolicy::Auto`]: iroh's public relays (run by n0) with n0's
//!   address lookup, and the application's own relays as a standby home,
//!   so peers stay reachable when n0's relays fail. The default.
//! * [`RelayPolicy::N0`]: n0's relays and address lookup only.
//! * [`RelayPolicy::Own`]: the application's own relays only.
//! * [`RelayPolicy::Disabled`]: direct paths only.
//! * [`RelayPolicy::Custom`]: these relays, with standby ones.
//!
//! The application's own relays are its to name: [`Relays`] pairs a policy
//! (or a whole [`RelayConfig`], read from configuration) with them, and
//! with the name of the home they make. Whether the primary home publishes
//! its address and looks peers up through n0 is a choice too
//! ([`AddressLookup`]): by default it does on n0's relays and does not on
//! any others.
//!
//! [`Relays::relay_homes`] says where endpoints are homed (one endpoint per
//! [`RelayHome`], each with the application's key, as [`homes`](crate::homes)
//! explains), and [`Relays::homes`] the [`Homes`] links route through.
//! [`NodeBuilder::bind_relays`](crate::node::NodeBuilder::bind_relays)
//! binds one endpoint per home with the application's binder, and with the
//! `iroh` feature `NodeBuilder::relays` binds iroh endpoints in one line.
//!
//! An application that binds one endpoint rather than one per home binds
//! [`Relays::single_home`]: under `auto`, n0's relays with the
//! application's own as fallback relays, which join the endpoint's relays
//! when n0's fail it (it has had no connected relay for
//! [`RelayConfig::fallback_after`], or one refuses it; `switchy_p2p`'s iroh
//! endpoint watches for that).
//!
//! ```rust
//! use switchy_connect::relays::{AddressLookup, HomeRelays, RelayPolicy, Relays};
//!
//! let relays = Relays::new(RelayPolicy::Auto).own(["https://relay.example"]);
//! let homes = relays.relay_homes();
//! assert_eq!(homes[0].name, "n0");
//! assert!(homes[0].lookup);
//! assert_eq!(homes[1].name, "own");
//! assert_eq!(homes[1].relays, HomeRelays::Listed(vec!["https://relay.example".into()]));
//! assert!(!homes[1].lookup, "a standby home never replaces the primary's record");
//!
//! // Its own relays, publishing and looking up through n0 all the same.
//! let own = Relays::new(RelayPolicy::Own)
//!     .own(["https://relay.example"])
//!     .lookup(AddressLookup::On);
//! assert!(own.relay_homes()[0].lookup);
//! ```
//!
//! With the `serde` feature, [`RelayPolicy`] and [`RelayConfig`] read from
//! any format serde reads, tagged by `mode`:
//!
//! ```toml
//! mode = "auto"                     # or "n0" ("default"), "own", "disabled"
//! ```
//!
//! ```toml
//! mode = "custom"
//! urls = ["https://a.example"]
//! standby = ["https://b.example"]   # optional; a second home
//! lookup = true                     # RelayConfig only: "auto" (default), "on"/true, "off"/false
//! fallback_after_ms = 10000         # RelayConfig only: the single endpoint's fallback wait
//! ```

use std::fmt;
use std::time::Duration;

use crate::homes::{Home, Homes};

/// How long an endpoint on n0's relays may go without a connected relay
/// before its fallback relays join, unless [`RelayConfig::fallback_after`]
/// says (`switchy_p2p`'s iroh default too).
pub const DEFAULT_FALLBACK_AFTER: Duration = Duration::from_secs(30);

/// The name of the home on n0's relays.
pub const N0_HOME: &str = "n0";
/// The name of the home on the application's own relays, unless
/// [`Relays::own_name`] names it.
pub const OWN_HOME: &str = "own";
/// The name of the primary home of [`RelayPolicy::Custom`].
pub const CUSTOM_HOME: &str = "custom";
/// The name of the standby home of [`RelayPolicy::Custom`].
pub const STANDBY_HOME: &str = "standby";
/// The name of the home of [`RelayPolicy::Disabled`].
pub const DIRECT_HOME: &str = "direct";

/// Which relays an application's endpoints use (see the
/// [module documentation](self)). Direct paths are always tried; a relay
/// carries traffic only until (or unless) one works.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "raw::Policy", into = "raw::Policy")
)]
pub enum RelayPolicy {
    /// n0's relays and address lookup, and the application's own relays
    /// ([`Relays::own`]) on a standby home of their own, which publishes
    /// nothing (so it never replaces the primary's lookup record). A single
    /// endpoint ([`Relays::single_home`]) takes the application's relays as
    /// fallback relays instead.
    #[default]
    Auto,
    /// n0's relays and address lookup only (`default` in configuration
    /// too).
    N0,
    /// The application's own relays only, without address lookup unless
    /// [`AddressLookup::On`].
    Own,
    /// Direct paths only: no relays, no address lookup unless
    /// [`AddressLookup::On`].
    Disabled,
    /// Only these relays, without address lookup unless
    /// [`AddressLookup::On`]. `standby` relays, when given, home a second
    /// endpoint of the same key, as the application's own relays do under
    /// [`Self::Auto`]; they must not be among `urls` (a relay serves one
    /// connection per endpoint id).
    Custom {
        /// The primary home's relays.
        urls: Vec<String>,
        /// The standby home's relays; empty for none.
        standby: Vec<String>,
    },
}

impl RelayPolicy {
    /// `urls` as a custom policy, without standby relays.
    #[must_use]
    pub fn custom(urls: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::Custom {
            urls: urls.into_iter().map(Into::into).collect(),
            standby: Vec::new(),
        }
    }

    /// The policy a configuration name chooses: `auto`, `n0` (or
    /// `default`), `own` or `disabled` (or `none`); `None` for any other
    /// (`custom` names no relays).
    #[must_use]
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "auto" => Some(Self::Auto),
            "n0" | "default" => Some(Self::N0),
            "own" => Some(Self::Own),
            "disabled" | "none" => Some(Self::Disabled),
            _ => None,
        }
    }

    /// The policy's name, as configuration writes its `mode`.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::N0 => "n0",
            Self::Own => "own",
            Self::Disabled => "disabled",
            Self::Custom { .. } => "custom",
        }
    }
}

impl fmt::Display for RelayPolicy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.name())
    }
}

/// Whether the primary home publishes its address and looks peers up by id
/// through n0's address lookup. Standby homes never do: two records of one
/// key would replace each other.
///
/// With the `serde` feature it reads `"auto"`, `"on"` or `"off"`, or a
/// boolean.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AddressLookup {
    /// On n0's relays, and not on any others.
    #[default]
    Auto,
    /// Always, whatever the relays (with none, it publishes direct
    /// addresses only).
    On,
    /// Never: peers are dialed by the addresses and relays they are given.
    Off,
}

impl AddressLookup {
    /// Whether a primary home looks up, on n0's relays (`n0`) or not.
    #[must_use]
    pub const fn resolve(self, n0: bool) -> bool {
        match self {
            Self::Auto => n0,
            Self::On => true,
            Self::Off => false,
        }
    }

    /// Its name in configuration: `auto`, `on` or `off`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Off => "off",
        }
    }
}

impl From<bool> for AddressLookup {
    fn from(on: bool) -> Self {
        if on { Self::On } else { Self::Off }
    }
}

/// A relay policy and the settings around it, as configuration states them
/// (see the [module documentation](self) for its serde form).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    feature = "serde",
    derive(serde::Serialize, serde::Deserialize),
    serde(try_from = "raw::Config", into = "raw::Config")
)]
pub struct RelayConfig {
    /// Which relays.
    pub policy: RelayPolicy,
    /// Whether the primary home uses n0's address lookup.
    pub lookup: AddressLookup,
    /// How long a single endpoint on n0's relays may go without a connected
    /// relay before the application's relays join it (`auto` only);
    /// [`DEFAULT_FALLBACK_AFTER`] unless set.
    pub fallback_after: Option<Duration>,
}

impl From<RelayPolicy> for RelayConfig {
    fn from(policy: RelayPolicy) -> Self {
        Self {
            policy,
            ..Self::default()
        }
    }
}

/// The relays a home's endpoint is homed on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HomeRelays {
    /// n0's relays, which the endpoint finds itself.
    N0 {
        /// Relays that join the endpoint's once n0's fail it: when it has
        /// had no connected relay for `fallback_after`, or one refuses it.
        /// Empty for none.
        fallback: Vec<String>,
        /// How long before the fallback relays join.
        fallback_after: Duration,
    },
    /// These relays only.
    Listed(Vec<String>),
    /// None: direct paths only.
    Disabled,
}

/// One place an endpoint is homed: its name (its backend's, in link reports
/// and route preference), its relays, and whether it uses n0's address
/// lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayHome {
    /// Its name.
    pub name: String,
    /// Its relays.
    pub relays: HomeRelays,
    /// Whether it publishes its address and looks peers up by id through
    /// n0's address lookup.
    pub lookup: bool,
}

impl RelayHome {
    /// The relays it names outright (a [`HomeRelays::Listed`] home's): the
    /// ones a dial through it may hint. Empty for n0's (which the endpoint
    /// finds itself) and for none.
    #[must_use]
    pub fn urls(&self) -> &[String] {
        match &self.relays {
            HomeRelays::Listed(urls) => urls,
            HomeRelays::N0 { .. } | HomeRelays::Disabled => &[],
        }
    }

    /// The home as [`Homes`] route through it: by name, on [`Self::urls`].
    #[must_use]
    pub fn home(&self) -> Home {
        Home::new(self.name.clone(), self.urls().iter().cloned())
    }

    /// Its relays as an iroh endpoint's ([`HomeRelays::N0`] with fallback
    /// relays is `Fallback`).
    #[cfg(feature = "iroh")]
    #[must_use]
    pub fn iroh_relay_mode(&self) -> switchy_p2p::iroh::RelayMode {
        use switchy_p2p::iroh::RelayMode;

        match &self.relays {
            HomeRelays::N0 { fallback, .. } if fallback.is_empty() => RelayMode::Default,
            HomeRelays::N0 { fallback, .. } => RelayMode::Fallback {
                urls: fallback.clone(),
            },
            HomeRelays::Listed(urls) => RelayMode::Custom { urls: urls.clone() },
            HomeRelays::Disabled => RelayMode::Disabled,
        }
    }

    /// An iroh endpoint configuration for `base` homed here: its relays
    /// ([`Self::iroh_relay_mode`]), its address lookup and its fallback
    /// wait, on iroh's default sockets.
    #[cfg(feature = "iroh")]
    #[must_use]
    pub fn iroh_config(&self, base: switchy_p2p::EndpointConfig) -> switchy_p2p::iroh::IrohConfig {
        let mut config = switchy_p2p::iroh::IrohConfig::new(base)
            .with_relay(self.iroh_relay_mode())
            .with_lookup(self.lookup);
        if let HomeRelays::N0 { fallback_after, .. } = &self.relays {
            config.fallback_after = *fallback_after;
        }
        config
    }
}

/// A relay configuration with the application's own relays: where its
/// endpoints are homed (see the [module documentation](self)).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Relays {
    config: RelayConfig,
    own: Vec<String>,
    own_name: String,
}

impl Default for Relays {
    fn default() -> Self {
        Self::new(RelayConfig::default())
    }
}

impl From<RelayPolicy> for Relays {
    fn from(policy: RelayPolicy) -> Self {
        Self::new(policy)
    }
}

impl From<RelayConfig> for Relays {
    fn from(config: RelayConfig) -> Self {
        Self::new(config)
    }
}

impl Relays {
    /// `config` (or a bare [`RelayPolicy`]), with no relays of the
    /// application's own yet ([`Self::own`]).
    #[must_use]
    pub fn new(config: impl Into<RelayConfig>) -> Self {
        Self {
            config: config.into(),
            own: Vec::new(),
            own_name: OWN_HOME.to_owned(),
        }
    }

    /// The application's own relays, as URLs: the standby home under
    /// [`RelayPolicy::Auto`] (none without them), and the only one under
    /// [`RelayPolicy::Own`].
    #[must_use]
    pub fn own(mut self, urls: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.own = urls.into_iter().map(Into::into).collect();
        self
    }

    /// The name of the home on the application's own relays ([`OWN_HOME`]
    /// unless named): its backend's name in link reports.
    #[must_use]
    pub fn own_name(mut self, name: impl Into<String>) -> Self {
        self.own_name = name.into();
        self
    }

    /// Whether the primary home uses n0's address lookup, overriding the
    /// configuration's.
    #[must_use]
    pub const fn lookup(mut self, lookup: AddressLookup) -> Self {
        self.config.lookup = lookup;
        self
    }

    /// How long a single endpoint waits for n0's relays before the
    /// application's join, overriding the configuration's.
    #[must_use]
    pub const fn fallback_after(mut self, after: Duration) -> Self {
        self.config.fallback_after = Some(after);
        self
    }

    /// Its configuration.
    #[must_use]
    pub const fn config(&self) -> &RelayConfig {
        &self.config
    }

    /// Its policy.
    #[must_use]
    pub const fn policy(&self) -> &RelayPolicy {
        &self.config.policy
    }

    /// The application's own relays.
    #[must_use]
    pub fn own_relays(&self) -> &[String] {
        &self.own
    }

    /// The name of the home on the application's own relays.
    #[must_use]
    pub fn own_home_name(&self) -> &str {
        &self.own_name
    }

    fn n0_home(&self, fallback: Vec<String>) -> RelayHome {
        RelayHome {
            name: N0_HOME.to_owned(),
            relays: HomeRelays::N0 {
                fallback,
                fallback_after: self.config.fallback_after.unwrap_or(DEFAULT_FALLBACK_AFTER),
            },
            lookup: self.config.lookup.resolve(true),
        }
    }

    fn listed_home(name: &str, urls: &[String], lookup: bool) -> RelayHome {
        RelayHome {
            name: name.to_owned(),
            relays: HomeRelays::Listed(urls.to_vec()),
            lookup,
        }
    }

    /// Where endpoints are homed, the primary first; only the primary may
    /// use address lookup.
    ///
    /// * `auto`: n0's relays, then the application's own (when it has any)
    ///   on a home of their own. The primary does not fall back to the
    ///   application's relays itself: two endpoints of one key on one
    ///   relay would displace each other.
    /// * `n0`, `own`, `disabled`: one home.
    /// * `custom`: its relays, then its `standby` relays when it has any.
    #[must_use]
    pub fn relay_homes(&self) -> Vec<RelayHome> {
        let lookup = self.config.lookup.resolve(false);
        match &self.config.policy {
            RelayPolicy::Auto => {
                let mut homes = vec![self.n0_home(Vec::new())];
                if !self.own.is_empty() {
                    homes.push(Self::listed_home(&self.own_name, &self.own, false));
                }
                homes
            }
            RelayPolicy::N0 => vec![self.n0_home(Vec::new())],
            RelayPolicy::Own => vec![Self::listed_home(&self.own_name, &self.own, lookup)],
            RelayPolicy::Disabled => vec![RelayHome {
                name: DIRECT_HOME.to_owned(),
                relays: HomeRelays::Disabled,
                lookup,
            }],
            RelayPolicy::Custom { urls, standby } => {
                let mut homes = vec![Self::listed_home(CUSTOM_HOME, urls, lookup)];
                if !standby.is_empty() {
                    homes.push(Self::listed_home(STANDBY_HOME, standby, false));
                }
                homes
            }
        }
    }

    /// The one home of an application binding a single endpoint: the
    /// primary, which under `auto` takes the application's own relays as
    /// fallback relays (see [`HomeRelays::N0`]). `custom`'s standby relays
    /// have no place on it.
    #[must_use]
    pub fn single_home(&self) -> RelayHome {
        match &self.config.policy {
            RelayPolicy::Auto => self.n0_home(self.own.clone()),
            _ => self
                .relay_homes()
                .into_iter()
                .next()
                .unwrap_or_else(|| self.n0_home(Vec::new())),
        }
    }

    /// [`Self::relay_homes`] as [`Homes`]: what links dial through, and
    /// where a plain dial retries ([`Homes::dial_with_retry`]).
    #[must_use]
    pub fn homes(&self) -> Homes {
        self.relay_homes().iter().map(RelayHome::home).collect()
    }
}

/// The flat forms configuration takes, checked as they convert.
#[cfg(feature = "serde")]
mod raw {
    use std::time::Duration;

    use super::{AddressLookup, RelayConfig, RelayPolicy};

    #[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
    #[serde(rename_all = "kebab-case")]
    pub enum Mode {
        Auto,
        #[serde(alias = "default")]
        N0,
        Own,
        Disabled,
        Custom,
    }

    #[derive(serde::Serialize, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct Policy {
        mode: Mode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        urls: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standby: Option<Vec<String>>,
    }

    #[derive(serde::Serialize, serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct Config {
        mode: Mode,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        urls: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        standby: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lookup: Option<AddressLookup>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fallback_after_ms: Option<u64>,
    }

    fn policy(
        mode: Mode,
        urls: Option<Vec<String>>,
        standby: Option<Vec<String>>,
    ) -> Result<RelayPolicy, String> {
        let policy = match mode {
            Mode::Custom => {
                return Ok(RelayPolicy::Custom {
                    urls: urls.ok_or("mode \"custom\" needs `urls`")?,
                    standby: standby.unwrap_or_default(),
                });
            }
            Mode::Auto => RelayPolicy::Auto,
            Mode::N0 => RelayPolicy::N0,
            Mode::Own => RelayPolicy::Own,
            Mode::Disabled => RelayPolicy::Disabled,
        };
        if urls.is_some() || standby.is_some() {
            return Err(format!(
                "`urls` and `standby` are for mode \"custom\", not \"{}\"",
                policy.name()
            ));
        }
        Ok(policy)
    }

    fn parts(policy: RelayPolicy) -> (Mode, Option<Vec<String>>, Option<Vec<String>>) {
        match policy {
            RelayPolicy::Auto => (Mode::Auto, None, None),
            RelayPolicy::N0 => (Mode::N0, None, None),
            RelayPolicy::Own => (Mode::Own, None, None),
            RelayPolicy::Disabled => (Mode::Disabled, None, None),
            RelayPolicy::Custom { urls, standby } => (
                Mode::Custom,
                Some(urls),
                (!standby.is_empty()).then_some(standby),
            ),
        }
    }

    impl TryFrom<Policy> for RelayPolicy {
        type Error = String;

        fn try_from(raw: Policy) -> Result<Self, String> {
            policy(raw.mode, raw.urls, raw.standby)
        }
    }

    impl From<RelayPolicy> for Policy {
        fn from(policy: RelayPolicy) -> Self {
            let (mode, urls, standby) = parts(policy);
            Self {
                mode,
                urls,
                standby,
            }
        }
    }

    impl TryFrom<Config> for RelayConfig {
        type Error = String;

        fn try_from(raw: Config) -> Result<Self, String> {
            Ok(Self {
                policy: policy(raw.mode, raw.urls, raw.standby)?,
                lookup: raw.lookup.unwrap_or_default(),
                fallback_after: raw.fallback_after_ms.map(Duration::from_millis),
            })
        }
    }

    impl From<RelayConfig> for Config {
        fn from(config: RelayConfig) -> Self {
            let (mode, urls, standby) = parts(config.policy);
            Self {
                mode,
                urls,
                standby,
                lookup: (config.lookup != AddressLookup::Auto).then_some(config.lookup),
                fallback_after_ms: config
                    .fallback_after
                    .map(|after| u64::try_from(after.as_millis()).unwrap_or(u64::MAX)),
            }
        }
    }

    impl serde::Serialize for AddressLookup {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            serializer.serialize_str(self.name())
        }
    }

    impl<'de> serde::Deserialize<'de> for AddressLookup {
        fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct Visitor;

            impl serde::de::Visitor<'_> for Visitor {
                type Value = AddressLookup;

                fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    formatter.write_str("\"auto\", \"on\", \"off\" or a boolean")
                }

                fn visit_bool<E: serde::de::Error>(self, on: bool) -> Result<AddressLookup, E> {
                    Ok(on.into())
                }

                fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<AddressLookup, E> {
                    match name {
                        "auto" => Ok(AddressLookup::Auto),
                        "on" => Ok(AddressLookup::On),
                        "off" => Ok(AddressLookup::Off),
                        _ => Err(E::unknown_variant(name, &["auto", "on", "off"])),
                    }
                }
            }

            deserializer.deserialize_any(Visitor)
        }
    }
}
