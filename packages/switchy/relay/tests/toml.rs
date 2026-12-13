//! iroh-relay's TOML configuration files.

#![cfg(feature = "toml")]
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::num::NonZeroU32;

use pretty_assertions::assert_eq;
use switchy_p2p::SecretKey;
use switchy_relay::{Access, CertMode, RateLimit, RelayConfig, TlsConfig};

/// A relay behind a TLS-terminating proxy, open to everyone, limiting
/// each client.
const BEHIND_A_PROXY: &str = r#"
enable_relay = true
http_bind_addr = "[::]:8080"
enable_quic_addr_discovery = false
enable_metrics = false

[limits]
accept_conn_limit = 20.0
accept_conn_burst = 100

[limits.client.rx]
bytes_per_second = 4194304
max_burst_bytes = 16777216
"#;

fn non_zero(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).unwrap()
}

#[test]
fn a_relay_behind_a_proxy_reads_as_iroh_relay_reads_it() {
    let config = RelayConfig::from_toml(BEHIND_A_PROXY).unwrap();
    assert!(config.enable_relay);
    assert_eq!(
        config.http_bind_addr(),
        "[::]:8080".parse::<SocketAddr>().unwrap()
    );
    assert!(config.tls.is_none());
    assert!(!config.enable_quic_addr_discovery);
    assert_eq!(config.metrics_bind_addr(), None);
    let limits = config.limits.clone().unwrap();
    assert_eq!(limits.accept_conn_limit, Some(20.0));
    assert_eq!(limits.accept_conn_burst, Some(100));
    assert_eq!(
        limits.client_rx(),
        Some(RateLimit::new(non_zero(4_194_304)).with_max_burst_bytes(non_zero(16_777_216)))
    );
    assert!(matches!(config.access, Access::Everyone));
    config.check().unwrap();
}

#[test]
fn an_empty_file_is_iroh_relays_defaults() {
    let config = RelayConfig::from_toml("").unwrap();
    assert!(config.enable_relay);
    assert_eq!(
        config.http_bind_addr(),
        "[::]:80".parse::<SocketAddr>().unwrap()
    );
    assert_eq!(
        config.metrics_bind_addr(),
        Some("[::]:9090".parse().unwrap())
    );
    assert!(config.tls.is_none() && config.limits.is_none());
}

#[test]
fn tls_sections_read_every_cert_mode() {
    let config = RelayConfig::from_toml(
        r#"
        enable_quic_addr_discovery = true
        [tls]
        cert_mode = "LetsEncrypt"
        hostname = "relay.example.com"
        contact = "ops@example.com"
        cert_dir = "/var/lib/relay"
        prod_tls = false
        "#,
    )
    .unwrap();
    let tls = config.tls.as_ref().unwrap();
    assert!(matches!(tls.cert_mode, CertMode::LetsEncrypt));
    assert_eq!(tls.hostname, ["relay.example.com"]);
    assert!(!tls.prod_tls);
    assert_eq!(config.https_bind_addr(), Some("[::]:443".parse().unwrap()));
    assert_eq!(config.quic_bind_addr(), Some("[::]:7842".parse().unwrap()));
    config.check().unwrap();

    let config = RelayConfig::from_toml(
        r#"
        [tls]
        cert_mode = "Manual"
        https_bind_addr = "0.0.0.0:8443"
        hostname = ["a.example", "b.example"]
        manual_cert_path = "/certs/relay.crt"
        manual_key_path = "/certs/relay.key"
        "#,
    )
    .unwrap();
    let tls = config.tls.as_ref().unwrap();
    assert!(matches!(tls.cert_mode, CertMode::Manual));
    assert_eq!(tls.hostname, ["a.example", "b.example"]);
    assert_eq!(tls.cert_path().to_str(), Some("/certs/relay.crt"));
    assert_eq!(
        config.https_bind_addr(),
        Some("0.0.0.0:8443".parse().unwrap())
    );

    let config =
        RelayConfig::from_toml("[tls]\ncert_mode = \"Reloading\"\ncert_dir = \"/c\"").unwrap();
    let tls = config.tls.as_ref().unwrap();
    assert!(matches!(tls.cert_mode, CertMode::Reloading));
    assert_eq!(tls.key_path().to_str(), Some("/c/default.key"));
}

#[test]
fn access_reads_every_iroh_form() {
    let first = SecretKey::generate().public();
    let second = SecretKey::generate().public();
    let config =
        RelayConfig::from_toml(&format!("access.allowlist = [\"{first}\", \"{second}\"]")).unwrap();
    let Access::Allowlist(ids) = &config.access else {
        panic!("an allowlist: {:?}", config.access);
    };
    assert_eq!(*ids, BTreeSet::from([first, second]));

    let config = RelayConfig::from_toml(&format!("access.denylist = [\"{first}\"]")).unwrap();
    assert!(matches!(&config.access, Access::Denylist(ids) if ids.contains(&first)));

    let config = RelayConfig::from_toml("access = \"everyone\"").unwrap();
    assert!(matches!(config.access, Access::Everyone));

    let config = RelayConfig::from_toml("access.shared_token = [\"a\", \"b\"]").unwrap();
    assert!(matches!(&config.access, Access::SharedToken(tokens) if tokens == &["a", "b"]));
    assert!(
        RelayConfig::from_toml("access.shared_token = [\"\"]")
            .unwrap()
            .check()
            .is_err()
    );
    assert!(RelayConfig::from_toml("access.http.url = \"https://auth.example\"").is_err());
}

#[test]
fn a_configuration_round_trips_through_toml() {
    let config = RelayConfig::new()
        .with_http_bind_addr("127.0.0.1:3340".parse().unwrap())
        .with_tls(TlsConfig::manual("/certs/a.crt", "/certs/a.key"))
        .with_quic_addr_discovery(true)
        .with_access(Access::allow([SecretKey::generate().public()]));
    let text = config.to_toml().unwrap();
    let back = RelayConfig::from_toml(&text).unwrap();
    assert_eq!(back.to_toml().unwrap(), text);
    assert_eq!(back.http_bind_addr, config.http_bind_addr);
}

#[test]
fn inconsistent_configurations_are_refused() {
    assert!(
        RelayConfig::from_toml("enable_quic_addr_discovery = true")
            .unwrap()
            .check()
            .is_err()
    );
    assert!(
        RelayConfig::from_toml("[tls]\ncert_mode = \"LetsEncrypt\"\ncontact = \"a@b.c\"")
            .unwrap()
            .check()
            .is_err()
    );
    assert!(RelayConfig::from_toml("[limits.client.rx]\nbytes_per_second = 0").is_err());
}
