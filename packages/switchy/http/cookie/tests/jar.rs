//! The storage and retrieval models of RFC 6265bis, including its section 5.4 prefix
//! examples, against an explicit clock.
#![allow(clippy::unwrap_used)]

use std::time::{Duration, SystemTime};

use switchy_http_cookie::{Api, Context, CookieJar, JarConfig, Rejection, SameSite};
use switchy_url::Url;

fn url(text: &str) -> Url {
    Url::parse(text).unwrap()
}

fn t0() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

const HTTP: Context = Context::SAME_SITE_HTTP;

fn header(jar: &mut CookieJar, to: &str, now: SystemTime) -> Option<String> {
    jar.header(&url(to), HTTP, now)
}

#[test]
fn host_only_and_domain_cookies() {
    let mut jar = CookieJar::new();
    let origin = url("https://www.example.com/");
    jar.set(&origin, "host=1", HTTP, t0()).unwrap();
    jar.set(&origin, "dom=2; Domain=example.com", HTTP, t0())
        .unwrap();
    jar.set(&origin, "dot=3; Domain=.EXAMPLE.com", HTTP, t0())
        .unwrap();
    assert_eq!(
        header(&mut jar, "https://www.example.com/", t0()).as_deref(),
        Some("host=1; dom=2; dot=3")
    );
    // Host-only cookies stay with the host; domain cookies reach subdomains and parent.
    assert_eq!(
        header(&mut jar, "https://a.b.example.com/", t0()).as_deref(),
        Some("dom=2; dot=3")
    );
    assert_eq!(
        header(&mut jar, "https://example.com/", t0()).as_deref(),
        Some("dom=2; dot=3")
    );
    assert_eq!(header(&mut jar, "https://notexample.com/", t0()), None);
    // A domain the host is not in.
    assert_eq!(
        jar.set(&origin, "x=1; Domain=other.com", HTTP, t0()),
        Err(Rejection::DomainMismatch)
    );
    assert_eq!(
        jar.set(&origin, "x=1; Domain=ww.example.com", HTTP, t0()),
        Err(Rejection::DomainMismatch)
    );
}

#[test]
fn public_suffix_domains() {
    let mut jar = CookieJar::new();
    let origin = url("https://www.example.com/");
    assert_eq!(
        jar.set(&origin, "x=1; Domain=com", HTTP, t0()),
        Err(Rejection::PublicSuffix)
    );
    // A public suffix that is the host itself becomes host-only.
    let tld = url("http://com/");
    jar.set(&tld, "y=1; Domain=com", HTTP, t0()).unwrap();
    assert!(jar.iter().any(|c| c.name == "y" && c.host_only));
    #[cfg(feature = "psl")]
    {
        let uk = url("https://shop.example.co.uk/");
        assert_eq!(
            jar.set(&uk, "x=1; Domain=co.uk", HTTP, t0()),
            Err(Rejection::PublicSuffix)
        );
        jar.set(&uk, "ok=1; Domain=example.co.uk", HTTP, t0())
            .unwrap();
        let pages = url("https://alice.github.io/");
        assert_eq!(
            jar.set(&pages, "x=1; Domain=github.io", HTTP, t0()),
            Err(Rejection::PublicSuffix)
        );
    }
}

#[test]
fn ip_hosts_never_suffix_match() {
    let mut jar = CookieJar::new();
    let ip = url("http://192.168.0.1/");
    jar.set(&ip, "a=1", HTTP, t0()).unwrap();
    jar.set(&ip, "b=2; Domain=192.168.0.1", HTTP, t0()).unwrap();
    assert_eq!(
        jar.set(&ip, "c=3; Domain=168.0.1", HTTP, t0()),
        Err(Rejection::DomainMismatch)
    );
    assert_eq!(
        header(&mut jar, "http://192.168.0.1/x", t0()).as_deref(),
        Some("a=1; b=2")
    );
}

#[test]
fn paths_and_ordering() {
    let mut jar = CookieJar::new();
    let page = url("https://example.com/docs/guide/intro.html");
    jar.set(&page, "default=1", HTTP, t0()).unwrap();
    jar.set(&page, "root=2; Path=/", HTTP, t0() + Duration::from_secs(1))
        .unwrap();
    jar.set(&page, "docs=3; Path=/docs", HTTP, t0()).unwrap();
    jar.set(&page, "slash=4; Path=/docs/", HTTP, t0()).unwrap();
    jar.set(&page, "rel=5; Path=relative", HTTP, t0()).unwrap();
    let stored: Vec<(String, String)> = jar
        .iter()
        .map(|c| (c.name.clone(), c.path.clone()))
        .collect();
    assert!(stored.contains(&("default".to_owned(), "/docs/guide".to_owned())));
    assert!(stored.contains(&("rel".to_owned(), "/docs/guide".to_owned())));
    // Longer paths first; equal lengths by creation time.
    assert_eq!(
        header(&mut jar, "https://example.com/docs/guide/x", t0()).as_deref(),
        Some("default=1; rel=5; slash=4; docs=3; root=2")
    );
    assert_eq!(
        header(&mut jar, "https://example.com/docs", t0()).as_deref(),
        Some("docs=3; root=2")
    );
    assert_eq!(
        header(&mut jar, "https://example.com/docsx", t0()).as_deref(),
        Some("root=2")
    );
    assert_eq!(
        header(&mut jar, "https://example.com/docs/guide", t0()).as_deref(),
        Some("default=1; rel=5; slash=4; docs=3; root=2")
    );
}

#[test]
fn expiry_max_age_and_the_400_day_cap() {
    let mut jar = CookieJar::new();
    let origin = url("https://example.com/");
    jar.set(&origin, "session=1", HTTP, t0()).unwrap();
    jar.set(&origin, "short=1; Max-Age=60", HTTP, t0()).unwrap();
    jar.set(
        &origin,
        "both=1; Expires=Thu, 01 Jan 2099 00:00:00 GMT; Max-Age=120",
        HTTP,
        t0(),
    )
    .unwrap();
    jar.set(
        &origin,
        "far=1; Expires=Thu, 01 Jan 2099 00:00:00 GMT",
        HTTP,
        t0(),
    )
    .unwrap();
    let far = jar.iter().find(|c| c.name == "far").unwrap();
    assert_eq!(far.expires, Some(t0() + Duration::from_secs(400 * 86_400)));
    let both = jar.iter().find(|c| c.name == "both").unwrap();
    assert_eq!(both.expires, Some(t0() + Duration::from_secs(120)));
    assert!(
        !jar.iter()
            .find(|c| c.name == "session")
            .unwrap()
            .is_persistent()
    );
    let later = t0() + Duration::from_secs(90);
    assert_eq!(
        header(&mut jar, "https://example.com/", later).as_deref(),
        Some("session=1; both=1; far=1")
    );
    // Max-Age=0 deletes.
    jar.set(&origin, "far=gone; Max-Age=0", HTTP, later)
        .unwrap();
    assert_eq!(
        header(&mut jar, "https://example.com/", later).as_deref(),
        Some("session=1; both=1")
    );
    // An Expires in the past deletes too.
    jar.set(
        &origin,
        "session=x; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
        HTTP,
        later,
    )
    .unwrap();
    jar.end_session();
    assert_eq!(
        header(&mut jar, "https://example.com/", later).as_deref(),
        Some("both=1")
    );
    assert_eq!(
        header(
            &mut jar,
            "https://example.com/",
            t0() + Duration::from_secs(121)
        ),
        None
    );
}

#[test]
fn replacing_keeps_the_creation_time() {
    let mut jar = CookieJar::new();
    let origin = url("https://example.com/");
    jar.set(&origin, "a=1", HTTP, t0()).unwrap();
    jar.set(&origin, "b=1", HTTP, t0() + Duration::from_secs(1))
        .unwrap();
    jar.set(&origin, "a=2", HTTP, t0() + Duration::from_secs(2))
        .unwrap();
    assert_eq!(jar.len(), 2);
    assert_eq!(
        header(&mut jar, "https://example.com/", t0()).as_deref(),
        Some("a=2; b=1")
    );
}

#[test]
fn secure_and_http_only() {
    let mut jar = CookieJar::new();
    let secure = url("https://example.com/");
    let insecure = url("http://example.com/");
    assert_eq!(
        jar.set(&insecure, "s=1; Secure", HTTP, t0()),
        Err(Rejection::SecureFromInsecure)
    );
    jar.set(&secure, "s=1; Secure", HTTP, t0()).unwrap();
    jar.set(&secure, "h=1; HttpOnly", HTTP, t0()).unwrap();
    assert_eq!(
        header(&mut jar, "http://example.com/", t0()).as_deref(),
        Some("h=1")
    );
    // A non-HTTP API (document.cookie) neither sees nor sets HttpOnly cookies.
    let script = Context {
        api: Api::NonHttp,
        ..HTTP
    };
    assert_eq!(jar.header(&secure, script, t0()).as_deref(), Some("s=1"));
    assert_eq!(
        jar.set(&secure, "x=1; HttpOnly", script, t0()),
        Err(Rejection::HttpOnly)
    );
    assert_eq!(
        jar.set(&secure, "h=2", script, t0()),
        Err(Rejection::HttpOnly)
    );
    // An insecure origin cannot shadow a secure cookie of the same name and path.
    assert_eq!(
        jar.set(&insecure, "s=evil", HTTP, t0()),
        Err(Rejection::ShadowsSecure)
    );
    jar.set(&insecure, "s=ok; Path=/other", HTTP, t0())
        .unwrap_err();
    let deeper = url("http://example.com/login/page");
    jar.set(&secure, "t=1; Secure; Path=/login", HTTP, t0())
        .unwrap();
    jar.set(&insecure, "t=fine; Path=/", HTTP, t0()).unwrap();
    assert_eq!(
        jar.set(&deeper, "t=evil; Path=/login/en", HTTP, t0()),
        Err(Rejection::ShadowsSecure)
    );
    // Loopback hosts count as secure.
    jar.set(&url("http://localhost:8080/"), "l=1; Secure", HTTP, t0())
        .unwrap();
    jar.set(&url("http://127.0.0.1/"), "l=1; Secure", HTTP, t0())
        .unwrap();
}

#[test]
fn same_site_enforcement() {
    let mut jar = CookieJar::new();
    let origin = url("https://example.com/");
    jar.set(&origin, "strict=1; SameSite=Strict", HTTP, t0())
        .unwrap();
    jar.set(&origin, "lax=1; SameSite=Lax", HTTP, t0()).unwrap();
    jar.set(&origin, "default=1", HTTP, t0()).unwrap();
    jar.set(&origin, "none=1; SameSite=None; Secure", HTTP, t0())
        .unwrap();
    assert_eq!(
        jar.set(&origin, "bad=1; SameSite=None", HTTP, t0()),
        Err(Rejection::SameSiteNoneInsecure)
    );
    let stored = jar.iter().find(|c| c.name == "default").unwrap();
    assert_eq!(stored.same_site, SameSite::Default);
    // Cross-site top-level navigation with GET: Lax and Default go, Strict does not.
    let navigation = Context {
        same_site: false,
        ..HTTP
    };
    assert_eq!(
        jar.header(&origin, navigation, t0()).as_deref(),
        Some("lax=1; default=1; none=1")
    );
    // A cross-site POST navigation, or a cross-site subresource: only None.
    let post = Context {
        safe_method: false,
        ..navigation
    };
    assert_eq!(jar.header(&origin, post, t0()).as_deref(), Some("none=1"));
    assert_eq!(
        jar.header(&origin, Context::CROSS_SITE_SUBRESOURCE, t0())
            .as_deref(),
        Some("none=1")
    );
    // Setting: a cross-site subresource may only set SameSite=None cookies.
    assert_eq!(
        jar.set(
            &origin,
            "x=1; SameSite=Lax",
            Context::CROSS_SITE_SUBRESOURCE,
            t0()
        ),
        Err(Rejection::CrossSite)
    );
    jar.set(
        &origin,
        "y=1; SameSite=None; Secure",
        Context::CROSS_SITE_SUBRESOURCE,
        t0(),
    )
    .unwrap();
    // A cross-site top-level navigation may set any.
    jar.set(&origin, "z=1; SameSite=Strict", navigation, t0())
        .unwrap();
}

#[test]
fn prefix_examples_from_section_5_4() {
    let secure = url("https://site.example/");
    let rejected = [
        "__Secure-SID=12345; Domain=site.example",
        "__secure-SID=12345; Domain=site.example",
        "__SECURE-SID=12345; Domain=site.example",
        "__Host-SID=12345",
        "__host-SID=12345; Secure",
        "__host-SID=12345; Domain=site.example",
        "__HOST-SID=12345; Domain=site.example; Path=/",
        "__Host-SID=12345; Secure; Domain=site.example; Path=/",
        "__host-SID=12345; Secure; Domain=site.example; Path=/",
        "__HOST-SID=12345; Secure; Domain=site.example; Path=/",
        "=__Secure-SID",
        "=__host-x",
    ];
    for field in rejected {
        let mut jar = CookieJar::new();
        assert_eq!(
            jar.set(&secure, field, HTTP, t0()),
            Err(Rejection::Prefix),
            "{field}"
        );
    }
    let accepted = [
        "__Secure-SID=12345; Domain=site.example; Secure",
        "__secure-SID=12345; Domain=site.example; Secure",
        "__SECURE-SID=12345; Domain=site.example; Secure",
        "__Host-SID=12345; Secure; Path=/",
        "__host-SID=12345; Secure; Path=/",
        "__HOST-SID=12345; Secure; Path=/",
    ];
    for field in accepted {
        let mut jar = CookieJar::new();
        jar.set(&secure, field, HTTP, t0()).unwrap();
    }
}

#[test]
fn nameless_cookies_and_empty_values() {
    let mut jar = CookieJar::new();
    let origin = url("https://example.com/");
    jar.set(&origin, "valueonly", HTTP, t0()).unwrap();
    jar.set(&origin, "empty=", HTTP, t0()).unwrap();
    assert_eq!(jar.set(&origin, "=", HTTP, t0()), Err(Rejection::Empty));
    assert_eq!(
        header(&mut jar, "https://example.com/", t0()).as_deref(),
        Some("valueonly; empty=")
    );
}

#[test]
fn eviction_limits() {
    let mut jar = CookieJar::with_config(JarConfig {
        max_per_domain: 3,
        max_total: 5,
        ..JarConfig::default()
    });
    let a = url("https://a.example/");
    for i in 0..5 {
        jar.set(&a, &format!("c{i}=1"), HTTP, t0() + Duration::from_secs(i))
            .unwrap();
    }
    // The least recently used went first.
    let names: Vec<String> = jar.iter().map(|c| c.name.clone()).collect();
    assert_eq!(names.len(), 3);
    assert!(names.contains(&"c4".to_owned()) && !names.contains(&"c0".to_owned()));
    let b = url("https://b.example/");
    for i in 0..3 {
        jar.set(
            &b,
            &format!("d{i}=1"),
            HTTP,
            t0() + Duration::from_secs(10 + i),
        )
        .unwrap();
    }
    assert_eq!(jar.len(), 5);
}

#[test]
fn persistence_round_trip() {
    let mut jar = CookieJar::new();
    let origin = url("https://example.com/");
    jar.set(&origin, "keep=1; Max-Age=3600; Secure", HTTP, t0())
        .unwrap();
    jar.set(&origin, "session=1", HTTP, t0()).unwrap();
    let saved = jar.persistent(t0());
    assert_eq!(saved.len(), 1);
    let mut restored = CookieJar::new();
    restored.load(saved, t0());
    assert_eq!(
        header(&mut restored, "https://example.com/", t0()).as_deref(),
        Some("keep=1")
    );
    // Expired cookies are dropped on load.
    let mut late = CookieJar::new();
    late.load(jar.persistent(t0()), t0() + Duration::from_secs(4000));
    assert_eq!(late.len(), 0);
}

#[cfg(feature = "serde")]
#[test]
fn serde_round_trip() {
    let mut jar = CookieJar::new();
    let origin = url("https://example.com/");
    jar.set(&origin, "keep=1; Max-Age=3600; SameSite=Strict", HTTP, t0())
        .unwrap();
    let json = serde_json::to_string(&jar.persistent(t0())).unwrap();
    assert!(json.contains("\"STRICT\""));
    let cookies: Vec<switchy_http_cookie::Cookie> = serde_json::from_str(&json).unwrap();
    assert_eq!(cookies, jar.persistent(t0()));
}
