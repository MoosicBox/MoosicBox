//! Relay policies: each mode's homes, their configuration forms, and nodes
//! bound by policy on the simulated network, moving to the application's
//! own relays when n0's die.

use std::time::Duration;

use pretty_assertions::assert_eq;
use switchy_async::time::timeout;
use switchy_p2p::simulator::{SimRelay, relay_url, simulate};
use switchy_p2p::{PeerAddr, RelayHints, SecretKey};

use crate::cross_backend_tests::{PROTOCOL, current, round_trip, until};
use crate::homes::Home;
use crate::homes_tests::homed_endpoint;
use crate::node::Node;
use crate::relays::{
    AddressLookup, DEFAULT_FALLBACK_AFTER, HomeRelays, RelayConfig, RelayHome, RelayPolicy, Relays,
};

const OWN: &str = "https://own.example";

fn own(policy: RelayPolicy) -> Relays {
    Relays::new(policy).own([OWN])
}

fn urls(urls: &[&str]) -> Vec<String> {
    urls.iter().map(|&url| url.to_owned()).collect()
}

/// Each home's name, relays and lookup, as one line.
fn describe(homes: &[RelayHome]) -> Vec<String> {
    homes
        .iter()
        .map(|home| {
            let relays = match &home.relays {
                HomeRelays::N0 {
                    fallback,
                    fallback_after,
                } => format!("n0 fallback={fallback:?} after={fallback_after:?}"),
                HomeRelays::Listed(urls) => format!("listed {urls:?}"),
                HomeRelays::Disabled => "disabled".to_owned(),
            };
            format!("{}: {relays} lookup={}", home.name, home.lookup)
        })
        .collect()
}

#[test]
fn each_policy_homes_its_endpoints() {
    let cases: [(RelayPolicy, &[&str]); 6] = [
        (
            RelayPolicy::Auto,
            &[
                "n0: n0 fallback=[] after=30s lookup=true",
                "own: listed [\"https://own.example\"] lookup=false",
            ],
        ),
        (
            RelayPolicy::N0,
            &["n0: n0 fallback=[] after=30s lookup=true"],
        ),
        (
            RelayPolicy::Own,
            &["own: listed [\"https://own.example\"] lookup=false"],
        ),
        (RelayPolicy::Disabled, &["direct: disabled lookup=false"]),
        (
            RelayPolicy::custom(["https://a.example"]),
            &["custom: listed [\"https://a.example\"] lookup=false"],
        ),
        (
            RelayPolicy::Custom {
                urls: urls(&["https://a.example"]),
                standby: urls(&["https://b.example"]),
            },
            &[
                "custom: listed [\"https://a.example\"] lookup=false",
                "standby: listed [\"https://b.example\"] lookup=false",
            ],
        ),
    ];
    for (policy, expected) in cases {
        assert_eq!(
            describe(&own(policy.clone()).relay_homes()),
            expected,
            "{policy:?}"
        );
    }
}

#[test]
fn a_single_endpoint_falls_back_to_the_applications_relays_under_auto() {
    let single = |policy: RelayPolicy| describe(&[own(policy).single_home()]);
    assert_eq!(
        single(RelayPolicy::Auto),
        ["n0: n0 fallback=[\"https://own.example\"] after=30s lookup=true"]
    );
    assert_eq!(
        describe(&[own(RelayPolicy::Auto)
            .fallback_after(Duration::from_secs(5))
            .single_home()]),
        ["n0: n0 fallback=[\"https://own.example\"] after=5s lookup=true"]
    );
    assert_eq!(
        single(RelayPolicy::N0),
        ["n0: n0 fallback=[] after=30s lookup=true"]
    );
    assert_eq!(
        single(RelayPolicy::Own),
        ["own: listed [\"https://own.example\"] lookup=false"]
    );
    assert_eq!(
        single(RelayPolicy::Disabled),
        ["direct: disabled lookup=false"]
    );
    // A single endpoint has no place for standby relays.
    assert_eq!(
        single(RelayPolicy::Custom {
            urls: urls(&["https://a.example"]),
            standby: urls(&["https://b.example"]),
        }),
        ["custom: listed [\"https://a.example\"] lookup=false"]
    );
    // Without relays of its own, auto is n0's alone.
    assert_eq!(
        describe(&Relays::new(RelayPolicy::Auto).relay_homes()),
        ["n0: n0 fallback=[] after=30s lookup=true"]
    );
    assert_eq!(
        describe(&[Relays::new(RelayPolicy::Auto).single_home()]),
        ["n0: n0 fallback=[] after=30s lookup=true"]
    );
}

#[test]
fn address_lookup_is_a_choice_for_the_primary_only() {
    let lookups = |relays: Relays| -> Vec<bool> {
        relays
            .relay_homes()
            .iter()
            .map(|home| home.lookup)
            .collect()
    };
    assert_eq!(
        lookups(own(RelayPolicy::Auto).lookup(AddressLookup::Off)),
        [false, false]
    );
    assert_eq!(
        lookups(own(RelayPolicy::Own).lookup(AddressLookup::On)),
        [true]
    );
    assert_eq!(
        lookups(own(RelayPolicy::N0).lookup(AddressLookup::Off)),
        [false]
    );
    assert_eq!(
        lookups(own(RelayPolicy::Disabled).lookup(AddressLookup::On)),
        [true]
    );
    assert_eq!(
        lookups(
            Relays::new(RelayPolicy::Custom {
                urls: urls(&["https://a.example"]),
                standby: urls(&["https://b.example"]),
            })
            .lookup(AddressLookup::On)
        ),
        [true, false]
    );
}

#[test]
fn homes_route_each_through_its_own_relays_under_the_applications_name() {
    let relays = own(RelayPolicy::Auto).own_name("project");
    assert_eq!(relays.own_home_name(), "project");
    let homes = relays.homes();
    assert_eq!(
        homes.iter().cloned().collect::<Vec<_>>(),
        [
            Home::new("n0", Vec::<String>::new()),
            Home::new("project", [OWN])
        ]
    );
    // n0's home dials every relay but the application's.
    assert_eq!(homes.hints("n0"), RelayHints::Except(urls(&[OWN])));
    assert_eq!(homes.hints("project"), RelayHints::Only(urls(&[OWN])));
    assert_eq!(
        own(RelayPolicy::Disabled).homes().relays(),
        Vec::<&str>::new()
    );
    assert_eq!(own(RelayPolicy::Own).single_home().urls(), urls(&[OWN]));
    assert_eq!(
        own(RelayPolicy::Auto).single_home().urls(),
        Vec::<String>::new()
    );
}

#[test]
fn policies_are_named_as_configuration_names_them() {
    for policy in [
        RelayPolicy::Auto,
        RelayPolicy::N0,
        RelayPolicy::Own,
        RelayPolicy::Disabled,
    ] {
        assert_eq!(RelayPolicy::named(policy.name()), Some(policy.clone()));
        assert_eq!(policy.to_string(), policy.name());
    }
    assert_eq!(RelayPolicy::named("default"), Some(RelayPolicy::N0));
    assert_eq!(RelayPolicy::named("none"), Some(RelayPolicy::Disabled));
    assert_eq!(RelayPolicy::named("custom"), None);
    assert_eq!(RelayPolicy::named("elsewhere"), None);
    assert_eq!(RelayPolicy::custom(["https://a.example"]).name(), "custom");
    assert_eq!(RelayPolicy::default(), RelayPolicy::Auto);
    assert_eq!(
        Relays::default().config(),
        &RelayConfig {
            policy: RelayPolicy::Auto,
            lookup: AddressLookup::Auto,
            fallback_after: None,
        }
    );
    assert_eq!(DEFAULT_FALLBACK_AFTER, Duration::from_secs(30));
}

#[cfg(feature = "iroh")]
#[test]
fn homes_become_iroh_endpoint_configurations() {
    use switchy_p2p::iroh::RelayMode;

    let single = own(RelayPolicy::Auto)
        .fallback_after(Duration::from_secs(7))
        .single_home();
    assert_eq!(
        single.iroh_relay_mode(),
        RelayMode::Fallback { urls: urls(&[OWN]) }
    );
    let config = single.iroh_config(switchy_p2p::EndpointConfig::new(SecretKey::generate()));
    assert_eq!(config.fallback_after, Duration::from_secs(7));
    assert!(config.looks_up());
    let modes: Vec<RelayMode> = own(RelayPolicy::Auto)
        .relay_homes()
        .iter()
        .map(RelayHome::iroh_relay_mode)
        .collect();
    assert_eq!(
        modes,
        [RelayMode::Default, RelayMode::Custom { urls: urls(&[OWN]) }]
    );
    assert_eq!(
        own(RelayPolicy::Disabled).single_home().iroh_relay_mode(),
        RelayMode::Disabled
    );
    let looking = own(RelayPolicy::Own)
        .lookup(AddressLookup::On)
        .single_home()
        .iroh_config(switchy_p2p::EndpointConfig::new(SecretKey::generate()));
    assert!(looking.looks_up());
}

#[cfg(feature = "serde")]
mod config {
    use pretty_assertions::assert_eq;

    use super::urls;
    use crate::relays::{AddressLookup, RelayConfig, RelayPolicy};

    #[derive(serde::Deserialize)]
    struct Holder<T> {
        relay: T,
    }

    fn json<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, String> {
        serde_json::from_str::<Holder<T>>(text)
            .map(|holder| holder.relay)
            .map_err(|error| error.to_string())
    }

    fn toml<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, String> {
        ::toml::from_str::<Holder<T>>(text)
            .map(|holder| holder.relay)
            .map_err(|error| error.to_string())
    }

    #[test]
    fn every_mode_and_alias_parses() {
        let cases = [
            (r#"{"mode":"auto"}"#, RelayPolicy::Auto),
            (r#"{"mode":"n0"}"#, RelayPolicy::N0),
            (r#"{"mode":"default"}"#, RelayPolicy::N0),
            (r#"{"mode":"own"}"#, RelayPolicy::Own),
            (r#"{"mode":"disabled"}"#, RelayPolicy::Disabled),
            (
                r#"{"mode":"custom","urls":["https://r.example"]}"#,
                RelayPolicy::custom(["https://r.example"]),
            ),
            (
                r#"{"mode":"custom","urls":["https://a.example"],"standby":["https://b.example"]}"#,
                RelayPolicy::Custom {
                    urls: urls(&["https://a.example"]),
                    standby: urls(&["https://b.example"]),
                },
            ),
        ];
        for (text, policy) in cases {
            let holder = format!(r#"{{"relay":{text}}}"#);
            assert_eq!(json::<RelayPolicy>(&holder), Ok(policy.clone()), "{text}");
            assert_eq!(
                json::<RelayConfig>(&holder),
                Ok(RelayConfig::from(policy)),
                "{text}"
            );
        }
        assert_eq!(
            toml::<RelayPolicy>(
                "[relay]\nmode = 'custom'\nurls = ['https://a.example']\nstandby = ['https://b.example']"
            ),
            Ok(RelayPolicy::Custom {
                urls: urls(&["https://a.example"]),
                standby: urls(&["https://b.example"]),
            })
        );
        assert_eq!(
            toml::<RelayPolicy>("relay = { mode = 'default' }"),
            Ok(RelayPolicy::N0)
        );
    }

    #[test]
    fn lookup_and_the_fallback_wait_are_settings() {
        let config: RelayConfig =
            toml("[relay]\nmode = 'own'\nlookup = 'on'\nfallback_after_ms = 1500").unwrap();
        assert_eq!(
            config,
            RelayConfig {
                policy: RelayPolicy::Own,
                lookup: AddressLookup::On,
                fallback_after: Some(std::time::Duration::from_millis(1500)),
            }
        );
        for (text, lookup) in [
            ("true", AddressLookup::On),
            ("false", AddressLookup::Off),
            ("'auto'", AddressLookup::Auto),
            ("'off'", AddressLookup::Off),
        ] {
            let config: RelayConfig =
                toml(&format!("[relay]\nmode = 'n0'\nlookup = {text}")).unwrap();
            assert_eq!(config.lookup, lookup, "{text}");
        }
        assert!(
            toml::<RelayConfig>("[relay]\nmode = 'n0'\nlookup = 'sometimes'")
                .unwrap_err()
                .contains("unknown variant `sometimes`")
        );
        // A bare policy takes no settings.
        assert!(
            toml::<RelayPolicy>("[relay]\nmode = 'n0'\nlookup = true")
                .unwrap_err()
                .contains("unknown field `lookup`")
        );
    }

    #[test]
    fn misplaced_or_missing_fields_are_refused() {
        let refused = |text: &str| json::<RelayPolicy>(&format!(r#"{{"relay":{text}}}"#));
        assert!(
            refused(r#"{"mode":"auto","urls":["https://a.example"]}"#)
                .unwrap_err()
                .contains("`urls` and `standby` are for mode \"custom\", not \"auto\"")
        );
        assert!(
            refused(r#"{"mode":"own","standby":[]}"#)
                .unwrap_err()
                .contains("not \"own\"")
        );
        assert!(
            refused(r#"{"mode":"custom"}"#)
                .unwrap_err()
                .contains("mode \"custom\" needs `urls`")
        );
        assert!(
            refused(r#"{"mode":"elsewhere"}"#)
                .unwrap_err()
                .contains("unknown variant `elsewhere`")
        );
        assert!(
            refused(r#"{"mode":"auto","colour":"blue"}"#)
                .unwrap_err()
                .contains("unknown field `colour`")
        );
        assert!(refused("{}").unwrap_err().contains("missing field `mode`"));
    }

    #[test]
    fn configuration_round_trips() {
        for config in [
            RelayConfig::default(),
            RelayConfig::from(RelayPolicy::N0),
            RelayConfig {
                policy: RelayPolicy::Custom {
                    urls: urls(&["https://a.example"]),
                    standby: urls(&["https://b.example"]),
                },
                lookup: AddressLookup::Off,
                fallback_after: Some(std::time::Duration::from_secs(2)),
            },
        ] {
            let text = serde_json::to_string(&config).unwrap();
            assert_eq!(serde_json::from_str::<RelayConfig>(&text).unwrap(), config);
            let policy = serde_json::to_string(&config.policy).unwrap();
            assert_eq!(
                serde_json::from_str::<RelayPolicy>(&policy).unwrap(),
                config.policy
            );
        }
        assert_eq!(
            serde_json::to_string(&RelayPolicy::N0).unwrap(),
            r#"{"mode":"n0"}"#
        );
        assert_eq!(
            serde_json::to_string(&RelayConfig::from(RelayPolicy::Own)).unwrap(),
            r#"{"mode":"own"}"#
        );
    }
}

/// The simulated relay standing in for n0's.
const N0_RELAY: &str = "n0-relay";
/// The simulated relay standing in for the application's own.
const OWN_RELAY: &str = "own-relay";

/// A node for `secret` homed as `relays` says, one simulated endpoint per
/// home on node `{prefix}-{index}`, n0's relays being [`N0_RELAY`].
async fn node(prefix: &str, secret: SecretKey, relays: &Relays) -> Node {
    Node::builder(secret.clone())
        .protocol(PROTOCOL)
        .dial_timeout(Duration::from_secs(20))
        .bind_relays(relays.clone(), |index, home| {
            let (node, secret) = (format!("{prefix}-{index}"), secret.clone());
            let urls = match &home.relays {
                HomeRelays::N0 { .. } => vec![relay_url(N0_RELAY)],
                HomeRelays::Listed(urls) => urls.clone(),
                HomeRelays::Disabled => Vec::new(),
            };
            let home = Home::new(home.name.clone(), urls);
            async move {
                Ok::<_, std::convert::Infallible>(homed_endpoint(&node, &secret, &home).await)
            }
        })
        .await
        .unwrap_or_else(|never| match never {})
        .build()
}

/// Under `auto`, two nodes link through n0's relays and their own, and
/// the link carries on over their own relays when n0's die.
#[test_log::test]
fn auto_moves_to_the_applications_relays_when_n0s_die() {
    simulate(61, || async {
        let _relays = [
            SimRelay::spawn(N0_RELAY, None).expect("spawn n0's relay"),
            SimRelay::spawn(OWN_RELAY, None).expect("spawn the own relay"),
        ];
        switchy_network::partition(["a-0", "a-1"], ["b-0", "b-1"]);
        let relays = Relays::new(RelayPolicy::Auto)
            .own([relay_url(OWN_RELAY)])
            .own_name("project");
        let a = node("a", SecretKey::generate(), &relays).await;
        let b = node("b", SecretKey::generate(), &relays).await;
        assert_eq!(a.homes(), &relays.homes());

        // n0's lookup would name the peer's n0 relay; the node adds its own.
        let link = a
            .connect(PeerAddr::new(b.id()).with_relay(relay_url(N0_RELAY)))
            .await
            .expect("connect");
        let accepted = timeout(Duration::from_secs(20), b.accept())
            .await
            .expect("accept in time")
            .expect("a link");
        until("a route through each home", Duration::from_secs(30), || {
            let mut backends: Vec<String> = link
                .routes()
                .into_iter()
                .map(|route| route.backend)
                .collect();
            backends.sort();
            backends == ["n0", "project"]
        })
        .await;
        switchy_network::node_down(N0_RELAY);
        until(
            "the link moves to the application's relays",
            Duration::from_secs(90),
            || current(&link).backend == "project",
        )
        .await;
        assert_eq!(link.close_reason(), None);
        round_trip(&link, &accepted, b"over the own relay").await;

        a.close(0, b"done").await;
        b.close(0, b"done").await;
    });
}
