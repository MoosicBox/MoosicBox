//! The network between real devices: QUIC, over iroh.
//!
//! It takes direct ways only. Relays, and looking up addresses by key, are iroh's public ones by
//! default, which would tell others about the server, so both are off until there is a relay of
//! our own.
//!
//! It doesn't ask the router to open a port to the internet either, which iroh does by default.

use std::{io, net::SocketAddr, time::Duration};

use switchy_connect::p2p::P2pBackend;
use switchy_p2p::{
    AddrHint, EndpointConfig, PeerAddr, PeerId, SecretKey, TransportLimits,
    iroh::{IrohConfig, IrohEndpoint, RelayMode},
};

/// How long until either end notices that the other is gone without a word. iroh asks after a
/// quiet peer every 5 seconds, so this leaves room for two lost answers.
const IDLE_TIMEOUT: Duration = Duration::from_secs(15);

/// The network as this device sees it, which others know by `key`. It listens on the UDP address
/// `listen` only, or on any free port of every interface.
///
/// # Errors
///
/// * If `listen` can't be used, such as when its port is taken
pub async fn network(
    key: SecretKey,
    listen: Option<SocketAddr>,
) -> io::Result<P2pBackend<IrohEndpoint>> {
    let limits = TransportLimits {
        max_idle_timeout: Some(IDLE_TIMEOUT),
        ..TransportLimits::default()
    };
    let mut base = EndpointConfig::new(key);
    base.limits = limits;
    let mut config = IrohConfig::new(base)
        .with_relay(RelayMode::Disabled)
        .with_port_mapping(false);
    config.bind_addr = listen;
    let endpoint = IrohEndpoint::bind(&config).await?;
    Ok(P2pBackend::new(endpoint).with_limits(limits))
}

/// The server known by `key`, at the UDP address `addr`.
#[must_use]
pub fn server_at(key: PeerId, addr: SocketAddr) -> PeerAddr {
    PeerAddr::new(key).with_hint(AddrHint::Direct(addr))
}
