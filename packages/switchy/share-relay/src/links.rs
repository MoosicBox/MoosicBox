//! How a relay writes its links, and reads slugs back from host names.

/// How a relay's links are written: `<scheme>://<slug>.<domain>[:<port>]/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicBase {
    /// `https`, or `http` for a relay without TLS anywhere.
    pub scheme: String,
    /// The domain every slug is a subdomain of (lowercase).
    pub domain: String,
    /// The public port; omitted from links when it is the scheme's default
    /// (443 for `https`, 80 otherwise).
    pub port: u16,
}

impl PublicBase {
    /// Links for `scheme` under `domain` on the scheme's default port.
    #[must_use]
    pub fn new(scheme: impl Into<String>, domain: impl Into<String>) -> Self {
        let scheme = scheme.into();
        let port = default_port(&scheme);
        Self {
            scheme,
            domain: domain.into().to_ascii_lowercase(),
            port,
        }
    }

    /// These links on `port`.
    #[must_use]
    pub const fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// Whether links are `https`: visitors reach them over TLS (served by
    /// the relay, or by a proxy in front of it).
    #[must_use]
    pub fn secure(&self) -> bool {
        self.scheme == "https"
    }

    /// The host name of `slug`: `<slug>.<domain>`.
    #[must_use]
    pub fn host_name(&self, slug: &str) -> String {
        format!("{slug}.{}", self.domain)
    }

    /// The link of `slug`.
    #[must_use]
    pub fn url(&self, slug: &str) -> String {
        if self.port == default_port(&self.scheme) {
            format!("{}://{slug}.{}/", self.scheme, self.domain)
        } else {
            format!("{}://{slug}.{}:{}/", self.scheme, self.domain, self.port)
        }
    }

    /// The slug an HTTP `Host` (`<slug>.<domain>`, with or without a port
    /// and a trailing dot, in any case) names; `None` for the domain itself
    /// and for anything else.
    #[must_use]
    pub fn slug_of(&self, host: &str) -> Option<String> {
        let name = host
            .rsplit_once(':')
            .filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit()))
            .map_or(host, |(name, _)| name)
            .trim_end_matches('.')
            .to_ascii_lowercase();
        let slug = name.strip_suffix(&format!(".{}", self.domain))?;
        (!slug.is_empty() && !slug.contains('.')).then(|| slug.to_owned())
    }
}

/// The port `scheme` is reached on when a link names none.
fn default_port(scheme: &str) -> u16 {
    match scheme {
        "https" => 443,
        _ => 80,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_name_their_slug_and_read_back() {
        let https = PublicBase::new("https", "Share.Example.com");
        assert_eq!(https.domain, "share.example.com");
        assert_eq!(https.port, 443);
        assert!(https.secure());
        assert_eq!(https.url("api-x"), "https://api-x.share.example.com/");
        assert_eq!(https.host_name("api-x"), "api-x.share.example.com");
        assert_eq!(
            https.clone().with_port(8443).url("api-x"),
            "https://api-x.share.example.com:8443/"
        );
        let http = PublicBase::new("http", "share.localhost");
        assert!(!http.secure());
        assert_eq!(http.url("x"), "http://x.share.localhost/");
        assert_eq!(
            http.with_port(443).url("x"),
            "http://x.share.localhost:443/"
        );
        for (host, slug) in [
            ("api-x.share.example.com", Some("api-x")),
            ("API-X.Share.Example.Com.", Some("api-x")),
            ("api-x.share.example.com:443", Some("api-x")),
            ("a.b.share.example.com", None),
            ("share.example.com", None),
            (".share.example.com", None),
            ("api.other.example", None),
        ] {
            assert_eq!(https.slug_of(host).as_deref(), slug, "{host}");
        }
    }
}
