//! `Alt-Svc` (RFC 7838): where else a server is.

/// Another place where a server says it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AltService {
    /// The protocol there, by its ALPN name.
    pub protocol: Vec<u8>,
    /// The host, if it is another one.
    pub host: Option<String>,
    /// The port.
    pub port: u16,
    /// How long to remember it, in seconds.
    pub max_age: u64,
}

/// Read an `Alt-Svc` field: the services, in the order the server prefers them. There are none
/// if it takes back all it said before (`clear`). What is malformed is left out.
///
/// `None` if there is nothing in it, so that nothing changes.
#[must_use]
pub fn parse_alt_svc(value: &str) -> Option<Vec<AltService>> {
    if value.trim() == "clear" {
        return Some(Vec::new());
    }
    let services: Vec<_> = split(value, ',').into_iter().filter_map(service).collect();
    (!services.is_empty()).then_some(services)
}

/// Split at `separator`, but not within quotes.
fn split(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut is_quoted, mut is_escaped) = (0, false, false);
    for (at, char) in text.char_indices() {
        match char {
            _ if is_escaped => is_escaped = false,
            '\\' if is_quoted => is_escaped = true,
            '"' => is_quoted = !is_quoted,
            _ if char == separator && !is_quoted => {
                parts.push(&text[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

fn service(text: &str) -> Option<AltService> {
    let mut parts = split(text, ';').into_iter();
    let (protocol, authority) = parts.next()?.trim().split_once('=')?;
    let authority = authority.trim().strip_prefix('"')?.strip_suffix('"')?;
    let (host, port) = authority.rsplit_once(':')?;
    let mut service = AltService {
        protocol: percent_decode(protocol.trim())?,
        host: (!host.is_empty()).then(|| host.to_ascii_lowercase()),
        port: port.parse().ok().filter(|port| *port != 0)?,
        max_age: 24 * 60 * 60,
    };
    for part in parts {
        if let Some((name, value)) = part.split_once('=')
            && name.trim().eq_ignore_ascii_case("ma")
        {
            service.max_age = value.trim().trim_matches('"').parse().ok()?;
        }
    }
    Some(service)
}

fn percent_decode(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let mut digit = || char::from(bytes.next()?).to_digit(16);
            let value = digit()? << 4 | digit()?;
            out.push(u8::try_from(value).ok()?);
        } else {
            out.push(byte);
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h3(port: u16, max_age: u64) -> AltService {
        AltService {
            protocol: b"h3".to_vec(),
            host: None,
            port,
            max_age,
        }
    }

    #[test]
    fn what_servers_send() {
        let google = r#"h3=":443"; ma=2592000,h3-29=":443"; ma=2592000"#;
        let services = parse_alt_svc(google).unwrap();
        assert_eq!(services[0], h3(443, 2_592_000));
        assert_eq!(services[1].protocol, b"h3-29");
        assert_eq!(parse_alt_svc(r#"h3=":8443""#), Some(vec![h3(8443, 86400)]));
        assert_eq!(
            parse_alt_svc(r#" h3 = ":443" ; persist=1; MA="60" "#),
            Some(vec![h3(443, 60)])
        );
        assert_eq!(parse_alt_svc(" clear "), Some(Vec::new()));
        let other = parse_alt_svc(r#"w%3Dx%3Ay#z="Alt.Example:80""#).unwrap();
        assert_eq!(other[0].protocol, b"w=x:y#z");
        assert_eq!(other[0].host.as_deref(), Some("alt.example"));
    }

    #[test]
    fn what_is_malformed_is_left_out() {
        for value in [
            "",
            "h3",
            "h3=:443",
            r#"h3=":""#,
            r#"h3=":0""#,
            r#"h3=":99999""#,
            r#"h3="443""#,
            r#"h3=":443"; ma=x"#,
            r#"%4=":443""#,
        ] {
            assert_eq!(parse_alt_svc(value), None, "{value}");
        }
        let one = parse_alt_svc(r#"x="a,b;c:1";ma=no, h3=":443""#);
        assert_eq!(one, Some(vec![h3(443, 86400)]));
    }
}
