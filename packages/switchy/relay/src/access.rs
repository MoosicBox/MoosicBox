//! Which endpoints may relay through a relay: [`Access`].

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use switchy_p2p::PeerId;

/// Which endpoints a relay admits.
///
/// In TOML (`access`), as in iroh-relay: `access = "everyone"`,
/// `access.allowlist = ["<endpoint id>", ...]`,
/// `access.denylist = [...]` or `access.shared_token = ["<token>", ...]`.
/// Endpoint ids are written as iroh writes them (hex or base32).
/// [`Self::Custom`] exists only in code.
///
/// ```rust
/// use switchy_p2p::SecretKey;
/// use switchy_relay::Access;
///
/// let friend = SecretKey::generate().public();
/// let only_friends = Access::allow([friend]);
/// // Or decide per client, from its id and the token it presented:
/// let tokens = Access::from_fn(|client| client.token.as_deref() == Some("s3cret"));
/// # let _ = (only_friends, tokens);
/// ```
#[derive(Clone, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
pub enum Access {
    /// Every endpoint.
    #[default]
    Everyone,
    /// Only these endpoints.
    Allowlist(BTreeSet<PeerId>),
    /// Every endpoint but these.
    Denylist(BTreeSet<PeerId>),
    /// Only clients presenting one of these bearer tokens (an
    /// `Authorization: Bearer <token>` header, or a `?token=` query
    /// parameter on the relay URL).
    SharedToken(Vec<String>),
    /// Whatever this policy decides.
    #[cfg_attr(feature = "serde", serde(skip))]
    Custom(Arc<dyn AccessPolicy>),
}

impl fmt::Debug for Access {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Everyone => formatter.write_str("Everyone"),
            Self::Allowlist(ids) => formatter.debug_tuple("Allowlist").field(ids).finish(),
            Self::Denylist(ids) => formatter.debug_tuple("Denylist").field(ids).finish(),
            Self::SharedToken(tokens) => write!(formatter, "SharedToken({} tokens)", tokens.len()),
            Self::Custom(_) => formatter.write_str("Custom(..)"),
        }
    }
}

impl Access {
    /// Only `ids`.
    #[must_use]
    pub fn allow(ids: impl IntoIterator<Item = PeerId>) -> Self {
        Self::Allowlist(ids.into_iter().collect())
    }

    /// Everyone but `ids`.
    #[must_use]
    pub fn deny(ids: impl IntoIterator<Item = PeerId>) -> Self {
        Self::Denylist(ids.into_iter().collect())
    }

    /// Only clients presenting one of `tokens`.
    #[must_use]
    pub fn shared_tokens(tokens: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self::SharedToken(tokens.into_iter().map(Into::into).collect())
    }

    /// Whatever `policy` decides.
    #[must_use]
    pub fn custom(policy: impl AccessPolicy) -> Self {
        Self::Custom(Arc::new(policy))
    }

    /// The clients `admit` returns `true` for (refused with no reason).
    #[must_use]
    pub fn from_fn(admit: impl Fn(&Client) -> bool + Send + Sync + 'static) -> Self {
        Self::custom(FnPolicy(admit))
    }

    pub(crate) fn check(&self) -> Result<(), crate::Error> {
        if let Self::SharedToken(tokens) = self
            && (tokens.is_empty() || tokens.iter().any(String::is_empty))
        {
            return Err(crate::Error::Config(
                "access.shared_token must list at least one token, none of them empty".into(),
            ));
        }
        Ok(())
    }

    /// Whether `client` is admitted.
    async fn decide(&self, client: &Client) -> Decision {
        match self {
            Self::Everyone => Decision::Allow,
            Self::Allowlist(ids) => Decision::allow_if(ids.contains(&client.peer)),
            Self::Denylist(ids) => Decision::allow_if(!ids.contains(&client.peer)),
            Self::SharedToken(tokens) => Decision::allow_if(
                client
                    .token
                    .as_ref()
                    .is_some_and(|token| tokens.contains(token)),
            ),
            Self::Custom(policy) => policy.on_connect(client).await,
        }
    }

    /// iroh-relay's access control running this.
    pub(crate) fn into_iroh(self) -> Arc<dyn iroh_relay::server::DynAccessControl> {
        match self {
            Self::Everyone => Arc::new(iroh_relay::server::AllowAll),
            access => Arc::new(IrohAccess(access)),
        }
    }
}

/// A client asking to relay.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Client {
    /// Its endpoint id.
    pub peer: PeerId,
    /// The bearer token it presented, if any.
    pub token: Option<String>,
    /// This connection's id, unique within the relay (one endpoint may
    /// hold several connections).
    pub connection: u64,
}

/// Whether a client may relay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// It may.
    Allow,
    /// It may not.
    Deny {
        /// Why, told to the client.
        reason: Option<String>,
    },
}

impl Decision {
    /// [`Self::Allow`] when `allow`, else [`Self::Deny`] with no reason.
    #[must_use]
    pub const fn allow_if(allow: bool) -> Self {
        if allow {
            Self::Allow
        } else {
            Self::Deny { reason: None }
        }
    }

    /// [`Self::Deny`] with `reason`.
    #[must_use]
    pub fn deny(reason: impl Into<String>) -> Self {
        Self::Deny {
            reason: Some(reason.into()),
        }
    }
}

/// An application's decision on which clients may relay
/// ([`Access::Custom`]).
#[async_trait]
pub trait AccessPolicy: Send + Sync + 'static {
    /// Whether `client` may relay; asked once per connection, before it
    /// is registered.
    async fn on_connect(&self, client: &Client) -> Decision;

    /// A connection [`Self::on_connect`] admitted has ended. It runs on
    /// the relay's tasks: it must not block.
    fn on_disconnect(&self, peer: PeerId, connection: u64) {
        let _ = (peer, connection);
    }
}

#[async_trait]
impl<P: AccessPolicy + ?Sized> AccessPolicy for Arc<P> {
    async fn on_connect(&self, client: &Client) -> Decision {
        (**self).on_connect(client).await
    }

    fn on_disconnect(&self, peer: PeerId, connection: u64) {
        (**self).on_disconnect(peer, connection);
    }
}

struct FnPolicy<F>(F);

#[async_trait]
impl<F: Fn(&Client) -> bool + Send + Sync + 'static> AccessPolicy for FnPolicy<F> {
    async fn on_connect(&self, client: &Client) -> Decision {
        Decision::allow_if((self.0)(client))
    }
}

/// [`Access`] as iroh-relay's access control.
struct IrohAccess(Access);

impl fmt::Debug for IrohAccess {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

/// A connection id's number (iroh-relay shows it, but has no getter).
fn connection_number(id: iroh_relay::server::ConnectionId) -> u64 {
    id.to_string().parse().unwrap_or_default()
}

/// `id` as a [`PeerId`] (every iroh endpoint id is one).
fn peer_id(id: &iroh_relay::server::ClientRequest) -> Option<PeerId> {
    PeerId::from_bytes(id.endpoint_id().as_bytes()).ok()
}

impl iroh_relay::server::AccessControl for IrohAccess {
    async fn on_connect(
        &self,
        request: &iroh_relay::server::ClientRequest,
    ) -> iroh_relay::server::Access {
        let Some(peer) = peer_id(request) else {
            return iroh_relay::server::Access::Deny { reason: None };
        };
        let client = Client {
            peer,
            token: request.auth_token(),
            connection: connection_number(request.connection_id()),
        };
        let decision = self.0.decide(&client).await;
        log::debug!(
            "switchy_relay: {} connection {}: {decision:?}",
            client.peer,
            client.connection
        );
        match decision {
            Decision::Allow => iroh_relay::server::Access::Allow,
            Decision::Deny { reason } => iroh_relay::server::Access::Deny { reason },
        }
    }

    fn on_disconnect(
        &self,
        endpoint_id: iroh_base::EndpointId,
        connection_id: iroh_relay::server::ConnectionId,
    ) {
        if let Access::Custom(policy) = &self.0
            && let Ok(peer) = PeerId::from_bytes(endpoint_id.as_bytes())
        {
            policy.on_disconnect(peer, connection_number(connection_id));
        }
    }
}
