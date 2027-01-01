//! Which servers said that they speak HTTP/3 (`Alt-Svc`, RFC 7838), and where it failed.
//!
//! Only used for the host that said so, and only kept in memory: who wants it to last keeps
//! [`Alternatives::servers`].

use std::{collections::BTreeMap, net::IpAddr, time::Duration};

use crate::{native::Http3Server, net::rt::time::Instant};

/// Of how many servers it is remembered.
const MAX: usize = 1000;
/// The longest that a server is believed.
const LONGEST: Duration = Duration::from_hours(30 * 24);
/// How long HTTP/3 is left alone after it failed once. It doubles each time.
const BROKEN: Duration = Duration::from_mins(5);
const MAX_BROKEN: Duration = Duration::from_hours(24);
/// A server is believed for longer once that makes this much of a difference, or a quarter of
/// what it says if that is less: not with each answer.
const RENEWAL: Duration = Duration::from_hours(1);
/// How long HTTP/3 may take to connect before HTTP/2 is tried as well, where it is known to work.
const HEAD_START: Duration = Duration::from_millis(300);
/// The same as long as it is not known whether the network lets it through at all.
const UNPROVEN_HEAD_START: Duration = Duration::from_millis(100);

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
pub struct Alternatives {
    servers: BTreeMap<String, Alternative>,
    /// How often [`Self::servers`] changed.
    changes: u64,
    /// Whether HTTP/3 worked when it was used last, whatever the server.
    works: Option<bool>,
}

impl Alternatives {
    /// The port at which `authority` speaks HTTP/3, if it is worth trying.
    pub fn port(&self, authority: &str, now: Instant) -> Option<u16> {
        let found = self.servers.get(authority)?;
        let is_usable = found.until > now && found.broken_until.is_none_or(|until| until <= now);
        is_usable.then_some(found.port)
    }

    /// Where `authority` answered last.
    pub fn address(&self, authority: &str) -> Option<IpAddr> {
        self.servers.get(authority)?.address
    }

    /// `authority` answered at `address`.
    pub fn answered(&mut self, authority: &str, address: Option<IpAddr>) {
        if let Some(known) = self.servers.get_mut(authority)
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
            if self.servers.remove(authority).is_some() {
                self.changes += 1;
            }
            return;
        };
        let lasts = Duration::from_secs(service.max_age).min(LONGEST);
        let until = now + lasts;
        if let Some(known) = self.servers.get_mut(authority) {
            if until < known.until || until > known.until + RENEWAL.min(lasts / 4) {
                known.until = until;
                self.changes += 1;
            }
            if known.port != service.port {
                known.port = service.port;
                known.failures = 0;
                known.broken_until = None;
                self.changes += 1;
            }
            return;
        }
        let new = Alternative {
            port: service.port,
            address: None,
            until,
            failures: 0,
            broken_until: None,
        };
        self.insert(authority.to_owned(), new);
    }

    fn insert(&mut self, authority: String, server: Alternative) {
        if self.servers.len() >= MAX {
            let first = self.servers.iter().min_by_key(|(_, known)| known.until);
            if let Some(first) = first.map(|(authority, _)| authority.clone()) {
                self.servers.remove(&first);
            }
        }
        self.servers.insert(authority, server);
        self.changes += 1;
    }

    /// How often what [`Self::servers`] gives changed (other than by time passing).
    pub const fn changes(&self) -> u64 {
        self.changes
    }

    /// The servers that are believed at `now`.
    pub fn servers(&self, now: Instant) -> Vec<Http3Server> {
        let known = self.servers.iter().filter(|(_, known)| known.until > now);
        known
            .map(|(authority, known)| Http3Server {
                authority: authority.clone(),
                port: known.port,
                lasts: known.until.saturating_duration_since(now),
                failures: known.failures,
                rests: known
                    .broken_until
                    .map_or(Duration::ZERO, |until| until.saturating_duration_since(now)),
            })
            .collect()
    }

    /// Believe `servers`, which were known before. What is known already counts more.
    pub fn restore(&mut self, servers: Vec<Http3Server>, now: Instant) {
        for server in servers {
            if server.lasts.is_zero() || self.servers.contains_key(&server.authority) {
                continue;
            }
            let rests = server.rests.min(MAX_BROKEN);
            let known = Alternative {
                port: server.port,
                address: None,
                until: now + server.lasts.min(LONGEST),
                failures: server.failures,
                broken_until: (!rests.is_zero()).then(|| now + rests),
            };
            self.insert(server.authority, known);
        }
    }

    /// How long HTTP/3 may take to connect before HTTP/2 is tried as well.
    pub const fn head_start(&self) -> Duration {
        match self.works {
            Some(true) => HEAD_START,
            None => UNPROVEN_HEAD_START,
            // (A network that lets nothing of it through fails for every server.)
            Some(false) => Duration::ZERO,
        }
    }

    /// HTTP/3 works with `authority`.
    pub fn works(&mut self, authority: &str) {
        self.works = Some(true);
        if let Some(known) = self.servers.get_mut(authority)
            && known.failures > 0
        {
            known.failures = 0;
            known.broken_until = None;
            self.changes += 1;
        }
    }

    /// HTTP/3 does not work with `authority`, for whatever is between.
    pub fn failed(&mut self, authority: &str, now: Instant) {
        self.works = Some(false);
        if let Some(known) = self.servers.get_mut(authority) {
            let factor = 1_u32 << known.failures.min(16);
            known.broken_until = Some(now + BROKEN.saturating_mul(factor).min(MAX_BROKEN));
            known.failures = known.failures.saturating_add(1);
            self.changes += 1;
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
        assert_eq!(known.servers.len(), MAX);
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

    #[test]
    fn servers_can_be_known_from_before() {
        let now = Instant::now();
        let after = |seconds| now + Duration::from_secs(seconds);
        let mut known = Alternatives::default();
        known.learn(HERE, HERE, r#"h3=":443"; ma=7200"#, now);
        known.learn("gone", "gone", r#"h3=":443"; ma=60"#, now);
        known.learn("broken", "broken", r#"h3=":8443""#, now);
        known.failed("broken", now);
        let changes = known.changes();
        // Hearing the same again is not worth keeping, hearing it much later is.
        known.learn(HERE, HERE, r#"h3=":443"; ma=7200"#, after(60));
        assert_eq!(known.changes(), changes);
        known.learn(HERE, HERE, r#"h3=":443"; ma=7200"#, after(2000));
        assert_eq!(known.changes(), changes + 1);

        let servers = known.servers(after(2100));
        assert_eq!(servers.len(), 2);
        let mut next = Alternatives::default();
        next.learn("new", "new", r#"h3=":1""#, now);
        next.restore(servers.clone(), now);
        assert_eq!(next.port(HERE, after(7000)), Some(443));
        assert_eq!(next.port(HERE, after(7200)), None);
        assert_eq!(next.port("new", now), Some(1));
        // (It rested long enough, but it failed before.)
        assert_eq!(next.port("broken", now), Some(8443));
        next.failed("broken", now);
        assert_eq!(next.port("broken", now + BROKEN), None);
        // What is known already counts more.
        next.restore(servers, now);
        assert_eq!(next.port("broken", now + BROKEN), None);
    }

    #[test]
    fn the_head_start_depends_on_the_network() {
        let now = Instant::now();
        let mut known = Alternatives::default();
        assert_eq!(known.head_start(), UNPROVEN_HEAD_START);
        known.failed(HERE, now);
        assert_eq!(known.head_start(), Duration::ZERO);
        known.works(HERE);
        assert_eq!(known.head_start(), HEAD_START);
    }
}
