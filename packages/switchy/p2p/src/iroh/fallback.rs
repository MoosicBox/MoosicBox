//! Fallback relays ([`RelayMode::Fallback`](super::RelayMode::Fallback)):
//! they join an endpoint's relays once its own fail it, and relays that
//! refuse it are dropped.

use std::sync::Arc;
use std::time::Duration;

use ::iroh::endpoint::RelayStatus;
use ::iroh::{RelayConfig, RelayUrl, Watcher as _};

use super::observe::EndpointLog;

/// Whether the home relays fail the endpoint: none is connected.
fn unserved(relays: &[RelayStatus]) -> bool {
    !relays.iter().any(RelayStatus::is_connected)
}

/// Why the endpoint falls back when a home relay refuses it (recording the
/// refusal first, so it precedes the fallback in the endpoint's events).
fn refusal(log: &EndpointLog, relays: &[RelayStatus]) -> Option<String> {
    relays.iter().find_map(|relay| {
        let reason = relay.auth_denied_reason()?;
        log.refused(relay.url(), reason);
        Some(format!(
            "relay {} refused the endpoint: {reason}",
            relay.url()
        ))
    })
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
    log: Arc<EndpointLog>,
) {
    let mut status = endpoint.home_relay_status();
    let mut added = false;
    loop {
        let relays = status.get();
        for relay in &relays {
            let Some(reason) = relay.auth_denied_reason() else {
                continue;
            };
            // Recorded once per relay and reason, whichever task sees it
            // first (the endpoint's watcher records refusals too).
            log.refused(relay.url(), reason);
            if !fallback.contains(relay.url()) && endpoint.remove_relay(relay.url()).await.is_some()
            {
                log.relays_removed(
                    vec![relay.url().to_string()],
                    format!("the relay refused the endpoint: {reason}"),
                );
            }
        }
        // Unreachable relays get a while to come back first.
        if !added {
            let why = if let Some(why) = refusal(&log, &relays) {
                Some(why)
            } else if unserved(&relays) && !served_within(&mut status, after).await {
                Some(
                    refusal(&log, &status.get())
                        .unwrap_or_else(|| format!("no home relay connected within {after:?}")),
                )
            } else {
                None
            };
            if let Some(why) = why {
                if endpoint.is_closed() {
                    return;
                }
                let mut joined = Vec::new();
                for url in &fallback {
                    if endpoint
                        .insert_relay(url.clone(), fallback_config(url))
                        .await
                        .is_none()
                    {
                        joined.push(url.to_string());
                    }
                }
                added = true;
                switchy_log::info!(relays = ?fallback, reason = %why, "p2p.iroh.relay.fallback");
                log.relays_added(joined, format!("fallback relays joined: {why}"));
                continue;
            }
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
