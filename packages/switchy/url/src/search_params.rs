//! `application/x-www-form-urlencoded` (URL Standard section 5) and `URLSearchParams`.

use std::fmt;

use crate::percent::{self, EncodeSet};

/// The `application/x-www-form-urlencoded` parser: name-value pairs from `input`.
#[must_use]
pub fn form_urlencoded_parse(input: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for sequence in input.split(|&b| b == b'&') {
        if sequence.is_empty() {
            continue;
        }
        let (name, value) = sequence
            .iter()
            .position(|&b| b == b'=')
            .map_or((sequence, &sequence[..0]), |i| {
                (&sequence[..i], &sequence[i + 1..])
            });
        out.push((decode_component(name), decode_component(value)));
    }
    out
}

fn decode_component(bytes: &[u8]) -> String {
    let replaced: std::borrow::Cow<'_, [u8]> = if bytes.contains(&b'+') {
        bytes
            .iter()
            .map(|&b| if b == b'+' { b' ' } else { b })
            .collect::<Vec<u8>>()
            .into()
    } else {
        bytes.into()
    };
    let decoded = percent::decode(&replaced);
    String::from_utf8_lossy(&decoded).into_owned()
}

/// Appends `input` encoded with the form-urlencoded set, spaces as `+`.
fn encode_component(out: &mut String, input: &str) {
    for part in input.split(' ').enumerate() {
        if part.0 > 0 {
            out.push('+');
        }
        percent::encode_into(out, part.1, EncodeSet::FORM_URLENCODED);
    }
}

/// The `application/x-www-form-urlencoded` serializer.
#[must_use]
pub fn form_urlencoded_serialize<'a, I, N, V>(pairs: I) -> String
where
    I: IntoIterator<Item = (N, V)>,
    N: AsRef<str> + 'a,
    V: AsRef<str> + 'a,
{
    let mut out = String::new();
    for (i, (name, value)) in pairs.into_iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        encode_component(&mut out, name.as_ref());
        out.push('=');
        encode_component(&mut out, value.as_ref());
    }
    out
}

/// `URLSearchParams`: an ordered list of name-value pairs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct UrlSearchParams {
    list: Vec<(String, String)>,
}

impl UrlSearchParams {
    /// An empty list.
    #[must_use]
    pub const fn new() -> Self {
        Self { list: Vec::new() }
    }

    /// Parses a query string; a single leading `?` is ignored.
    #[must_use]
    pub fn parse(input: &str) -> Self {
        let input = input.strip_prefix('?').unwrap_or(input);
        Self {
            list: form_urlencoded_parse(input.as_bytes()),
        }
    }

    /// Builds the list from pairs.
    #[must_use]
    pub fn from_pairs<I, N, V>(pairs: I) -> Self
    where
        I: IntoIterator<Item = (N, V)>,
        N: Into<String>,
        V: Into<String>,
    {
        Self {
            list: pairs
                .into_iter()
                .map(|(n, v)| (n.into(), v.into()))
                .collect(),
        }
    }

    /// `size`: the number of pairs.
    #[must_use]
    pub const fn size(&self) -> usize {
        self.list.len()
    }

    /// Whether there are no pairs.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// `append(name, value)`.
    pub fn append(&mut self, name: &str, value: &str) {
        self.list.push((name.to_string(), value.to_string()));
    }

    /// `delete(name, value)`: removes pairs named `name` (and with `value`, if given).
    pub fn delete(&mut self, name: &str, value: Option<&str>) {
        self.list
            .retain(|(n, v)| !(n == name && value.is_none_or(|value| v == value)));
    }

    /// `get(name)`: the first value named `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&str> {
        self.list
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// `getAll(name)`.
    #[must_use]
    pub fn get_all(&self, name: &str) -> Vec<&str> {
        self.list
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    /// `has(name, value)`.
    #[must_use]
    pub fn has(&self, name: &str, value: Option<&str>) -> bool {
        self.list
            .iter()
            .any(|(n, v)| n == name && value.is_none_or(|value| v == value))
    }

    /// `set(name, value)`: replaces the first pair named `name` and removes the others,
    /// or appends.
    pub fn set(&mut self, name: &str, value: &str) {
        if let Some(i) = self.list.iter().position(|(n, _)| n == name) {
            value.clone_into(&mut self.list[i].1);
            let mut index = 0;
            self.list.retain(|(n, _)| {
                let keep = index <= i || n != name;
                index += 1;
                keep
            });
        } else {
            self.append(name, value);
        }
    }

    /// `sort()`: stable sort by name, comparing UTF-16 code units.
    pub fn sort(&mut self) {
        self.list
            .sort_by(|(a, _), (b, _)| a.encode_utf16().cmp(b.encode_utf16()));
    }

    /// Iterates the pairs in order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.list.iter().map(|(n, v)| (n.as_str(), v.as_str()))
    }

    /// The names, in order (`keys()`).
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.list.iter().map(|(n, _)| n.as_str())
    }

    /// The values, in order (`values()`).
    pub fn values(&self) -> impl Iterator<Item = &str> {
        self.list.iter().map(|(_, v)| v.as_str())
    }
}

impl fmt::Display for UrlSearchParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&form_urlencoded_serialize(self.iter()))
    }
}

impl<'a> IntoIterator for &'a UrlSearchParams {
    type Item = (&'a str, &'a str);
    type IntoIter = std::iter::Map<
        std::slice::Iter<'a, (String, String)>,
        fn(&'a (String, String)) -> (&'a str, &'a str),
    >;

    fn into_iter(self) -> Self::IntoIter {
        self.list.iter().map(|(n, v)| (n.as_str(), v.as_str()))
    }
}

impl<N: Into<String>, V: Into<String>> FromIterator<(N, V)> for UrlSearchParams {
    fn from_iter<T: IntoIterator<Item = (N, V)>>(iter: T) -> Self {
        Self::from_pairs(iter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api() {
        let mut p = UrlSearchParams::parse("?a=1&b=2&a=3&c+d=%20e&&f");
        assert_eq!(p.size(), 5);
        assert_eq!(p.get("a"), Some("1"));
        assert_eq!(p.get_all("a"), vec!["1", "3"]);
        assert_eq!(p.get("c d"), Some(" e"));
        assert_eq!(p.get("f"), Some(""));
        assert!(p.has("a", Some("3")));
        assert!(!p.has("a", Some("4")));
        p.set("a", "x");
        assert_eq!(p.to_string(), "a=x&b=2&c+d=+e&f=");
        p.delete("b", Some("3"));
        assert!(p.has("b", None));
        p.delete("b", None);
        p.append("\u{1f600}", "1");
        p.append("\u{fb03}", "2");
        p.sort();
        let keys: Vec<&str> = p.keys().collect();
        assert_eq!(keys, vec!["a", "c d", "f", "\u{1f600}", "\u{fb03}"]);
        assert_eq!(
            form_urlencoded_serialize([("a b", "~*'!")]),
            "a+b=%7E*%27%21"
        );
    }
}
