//! Which servers said that they speak HTTP/3 (`Alt-Svc`, RFC 7838), and where it failed.
//!
//! Only kept in memory, and only used for the host that said so.

use std::{collections::BTreeMap, net::IpAddr, time::Duration};

use crate::net::rt::time::Instant;

/// Of how many servers it is remembered.
const MAX: usize = 1000;
/// The longest that a server is believed.
const LONGEST: Duration = Duration::from_hours(30 * 24);
/// How long HTTP/3 is left alone after it failed once. It doubles each time.
const BROKEN: Duration = Duration::from_mins(5);
const MAX_BROKEN: Duration = Duration::from_hours(24);

#[derive(Debug)]
struct Alternative {
    port: u16,
    /// Where the server answered last.
    address: Option<IpAddr>,
    until: Instant,
    failures: u32,
    broken_until: Option<Instant>,
}

/// Servers by authority.
#[derive(Debug, Default)]
pub struct Alternatives(BTreeMap<String, Alternative>);

impl Alternatives {
    /// The port at which `authority` speaks HTTP/3, if it is worth trying.
    pub fn port(&self, authority: &str, now: Instant) -> Option<u16> {
        let found = self.0.get(authority)?;
        let is_usable = found.until > now && found.broken_until.is_none_or(|until| until <= now);
        is_usable.then_some(found.port)
    }

    /// Where `authority` answered last.
    pub fn address(&self, authority: &str) -> Option<IpAddr> {
        self.0.get(authority)?.address
    }

    /// `authority` answered at `address`.
    pub fn answered(&mut self, authority: &str, address: Option<IpAddr>) {
        if let Some(known) = self.0.get_mut(authority)
            && address.is_some()
        {
            known.address = address;
        }
    }

    /// `authority`, at `host`, sent this `Alt-Svc`.
    pub fn learn(&mut self, authority: &str, host: &str, value: &str, now: Instant) {
        let Some(services) = switchy_http_wire::parse_alt_svc(value) else {
            return;
        };
        let service = services.into_iter().find(|service| {
            let is_here = (service.host.as_deref()).is_none_or(|x| x.eq_ignore_ascii_case(host));
            service.protocol == b"h3" && is_here && service.max_age > 0
        });
        let Some(service) = service else {
            self.0.remove(authority);
            return;
        };
        let until = now + Duration::from_secs(service.max_age).min(LONGEST);
        if let Some(known) = self.0.get_mut(authority) {
            known.until = until;
            if known.port != service.port {
                known.port = service.port;
                known.failures = 0;
                known.broken_until = None;
            }
            return;
        }
        if self.0.len() >= MAX {
            let first = self.0.iter().min_by_key(|(_, known)| known.until);
            if let Some(first) = first.map(|(authority, _)| authority.clone()) {
                self.0.remove(&first);
            }
        }
        self.0.insert(
            authority.to_owned(),
            Alternative {
                port: service.port,
                address: None,
                until,
                failures: 0,
                broken_until: None,
            },
        );
    }

    /// HTTP/3 works with `authority`.
    pub fn works(&mut self, authority: &str) {
        if let Some(known) = self.0.get_mut(authority) {
            known.failures = 0;
            known.broken_until = None;
        }
    }

    /// HTTP/3 does not work with `authority`, for whatever is between.
    pub fn failed(&mut self, authority: &str, now: Instant) {
        if let Some(known) = self.0.get_mut(authority) {
            let factor = 1_u32 << known.failures.min(16);
            known.broken_until = Some(now + BROKEN.saturating_mul(factor).min(MAX_BROKEN));
            known.failures += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HERE: &str = "example.com";

    #[test]
    fn servers_are_believed_as_long_as_they_say() {
        let now = Instant::now();
        let after = |seconds| now + Duration::from_secs(seconds);
        let mut known = Alternatives::default();
        known.learn(HERE, HERE, r#"h2=":1", h3=":443"; ma=60"#, now);
        assert_eq!(known.port(HERE, after(59)), Some(443));
        assert_eq!(known.port(HERE, after(60)), None);
        assert_eq!(known.port("other.example", now), None);
        let address = Some([192, 0, 2, 1].into());
        known.answered(HERE, address);
        known.answered(HERE, None);
        assert_eq!(known.address(HERE), address);
        known.learn(HERE, HERE, "nonsense", now);
        assert_eq!(known.port(HERE, now), Some(443));
        known.learn(HERE, HERE, "clear", now);
        assert_eq!(known.port(HERE, now), None);
        known.learn(HERE, HERE, r#"h3="other.example:443""#, now);
        assert_eq!(known.port(HERE, now), None);
        known.learn(HERE, HERE, &format!(r#"h3=":443"; ma={}"#, u64::MAX), now);
        assert_eq!(known.port(HERE, now), Some(443));
        for number in 0..2 * MAX {
            known.learn(&number.to_string(), HERE, r#"h3=":443"; ma=60"#, now);
        }
        assert_eq!(known.0.len(), MAX);
        assert_eq!(known.port(HERE, now), Some(443));
    }

    #[test]
    fn where_it_fails_it_is_left_alone_for_longer_and_longer() {
        let now = Instant::now();
        let mut known = Alternatives::default();
        let field = r#"h3=":443""#;
        known.learn(HERE, HERE, field, now);
        known.failed(HERE, now);
        known.learn(HERE, HERE, field, now);
        assert_eq!(known.port(HERE, now + BROKEN / 2), None);
        assert_eq!(known.port(HERE, now + BROKEN), Some(443));
        known.failed(HERE, now);
        assert_eq!(known.port(HERE, now + BROKEN), None);
        assert_eq!(known.port(HERE, now + 2 * BROKEN), Some(443));
        known.works(HERE);
        known.failed(HERE, now);
        assert_eq!(known.port(HERE, now + BROKEN), Some(443));
        known.learn(HERE, HERE, r#"h3=":8443""#, now);
        assert_eq!(known.port(HERE, now), Some(8443));
    }
}
