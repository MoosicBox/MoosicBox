//! Fallback relays ([`RelayMode::Fallback`](super::RelayMode::Fallback)):
//! they join an endpoint's relays once its own fail it, and relays that
//! refuse it are dropped.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ::iroh::endpoint::RelayStatus;
use ::iroh::{RelayConfig, RelayUrl, Watcher as _};

/// Relays that refused an endpoint, by URL, with their reasons. Kept after
/// they are dropped, so the endpoint's status still names them.
pub type Refusals = Arc<Mutex<BTreeMap<String, String>>>;

/// Record a refusal.
pub fn record(refusals: &Refusals, url: &RelayUrl, reason: &str) {
    refusals
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(url.to_string(), reason.to_owned());
}

/// A snapshot of the refusals.
pub fn refused(refusals: &Refusals) -> BTreeMap<String, String> {
    refusals
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Whether the home relays fail the endpoint: none is connected.
fn unserved(relays: &[RelayStatus]) -> bool {
    !relays.iter().any(RelayStatus::is_connected)
}

/// Whether a home relay refuses the endpoint.
fn any_refused(relays: &[RelayStatus]) -> bool {
    relays
        .iter()
        .any(|relay| relay.auth_denied_reason().is_some())
}

/// The relay configuration a fallback relay joins with.
pub fn fallback_config(url: &RelayUrl) -> Arc<RelayConfig> {
    let mut config = RelayConfig::from(url.clone());
    // Fallback relays need not run QUIC address discovery.
    config.quic = None;
    Arc::new(config)
}

/// Add `fallback` to `endpoint`'s relays once its own fail it (it has had
/// no connected home relay for `after`, or one refuses it), and drop each
/// relay that refuses it; until the endpoint closes.
///
/// iroh makes the relay it measures as nearest its home among those that
/// answer, so with the fallback relays added it moves to them while the
/// default ones are unreachable, and may stay there after they return. A
/// relay that refuses the endpoint still answers its latency probes, so it
/// is dropped rather than outranked.
pub async fn fall_back(
    endpoint: ::iroh::Endpoint,
    fallback: Vec<RelayUrl>,
    after: Duration,
    refusals: Refusals,
) {
    let mut status = endpoint.home_relay_status();
    let mut added = false;
    // Relays that refused the endpoint, each reported once.
    let mut refusing = BTreeSet::new();
    loop {
        let relays = status.get();
        for relay in &relays {
            let Some(reason) = relay.auth_denied_reason() else {
                continue;
            };
            if !refusing.insert(relay.url().clone()) {
                continue;
            }
            record(&refusals, relay.url(), reason);
            switchy_log::warn!(relay = %relay.url(), reason, "p2p.iroh.relay.refused");
            if !fallback.contains(relay.url()) {
                endpoint.remove_relay(relay.url()).await;
            }
        }
        // Unreachable relays get a while to come back first.
        if !added
            && (any_refused(&relays)
                || (unserved(&relays) && !served_within(&mut status, after).await))
        {
            if endpoint.is_closed() {
                return;
            }
            for url in &fallback {
                endpoint
                    .insert_relay(url.clone(), fallback_config(url))
                    .await;
            }
            added = true;
            switchy_log::info!(relays = ?fallback, "p2p.iroh.relay.fallback");
            continue;
        }
        if status.updated().await.is_err() {
            // The endpoint is gone.
            return;
        }
    }
}

/// Whether a home relay connects within `after`; `false` as soon as one
/// refuses the endpoint, or the endpoint is gone.
async fn served_within(
    status: &mut impl ::iroh::Watcher<Value = Vec<RelayStatus>>,
    after: Duration,
) -> bool {
    switchy_async::tokio::time::timeout(after, async {
        loop {
            let relays = status.get();
            if any_refused(&relays) {
                return false;
            }
            if !unserved(&relays) {
                return true;
            }
            if status.updated().await.is_err() {
                return false;
            }
        }
    })
    .await
    .unwrap_or(false)
}
