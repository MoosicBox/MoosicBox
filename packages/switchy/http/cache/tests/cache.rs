//! RFC 9111 behaviour through `HttpCache` with an explicit clock: storing rules,
//! freshness (explicit and heuristic), age, request directives, `Vary`, validation
//! and freshening, stale-while-revalidate / stale-if-error, invalidation, and the
//! memory storage's limits.
#![allow(clippy::unwrap_used, clippy::too_many_lines)]

use std::time::{Duration, SystemTime};

use switchy_http_cache::{
    Decision, Entry, HttpCache, Lookup, MemoryStorage, Policy, Request, Response, Storage,
    format_http_date, policy,
};
use switchy_http_wire::Headers;

fn t(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + seconds)
}

fn headers(fields: &[(&str, &str)]) -> Headers {
    let mut out = Headers::new();
    for (name, value) in fields {
        out.append(name, value).unwrap();
    }
    out
}

fn get(url: &str, fields: &[(&str, &str)]) -> Request {
    Request {
        method: "GET".to_owned(),
        url: url.to_owned(),
        headers: headers(fields),
    }
}

fn response(status: u16, fields: &[(&str, &str)]) -> Response {
    Response {
        status,
        headers: headers(fields),
    }
}

fn cache() -> HttpCache<MemoryStorage> {
    HttpCache::new(MemoryStorage::new(1 << 20), Policy::default())
}

fn date(at: SystemTime) -> String {
    format_http_date(at)
}

const URL: &str = "https://example.com/a";

#[test]
fn storable_responses() {
    let policy = Policy::default();
    let shared = Policy {
        shared: true,
        ..Policy::default()
    };
    let request = get(URL, &[]);
    let ok = |fields: &[(&str, &str)]| response(200, fields);
    assert!(policy::is_storable(&policy, &request, &ok(&[])));
    assert!(!policy::is_storable(
        &policy,
        &request,
        &ok(&[("Cache-Control", "no-store")])
    ));
    assert!(!policy::is_storable(
        &policy,
        &get(URL, &[("Cache-Control", "no-store")]),
        &ok(&[])
    ));
    assert!(policy::is_storable(
        &policy,
        &request,
        &ok(&[("Cache-Control", "private")])
    ));
    assert!(!policy::is_storable(
        &shared,
        &request,
        &ok(&[("Cache-Control", "private")])
    ));
    // Shared caches and Authorization.
    let authorized = get(URL, &[("Authorization", "Bearer x")]);
    assert!(!policy::is_storable(
        &shared,
        &authorized,
        &ok(&[("Cache-Control", "max-age=60")])
    ));
    assert!(policy::is_storable(
        &shared,
        &authorized,
        &ok(&[("Cache-Control", "public, max-age=60")])
    ));
    // Statuses: 302 only with explicit freshness; 206 and 1xx never.
    assert!(!policy::is_storable(&policy, &request, &response(302, &[])));
    assert!(policy::is_storable(
        &policy,
        &request,
        &response(302, &[("Cache-Control", "max-age=5")])
    ));
    assert!(!policy::is_storable(
        &policy,
        &request,
        &response(206, &[("Cache-Control", "max-age=5")])
    ));
    assert!(policy::is_storable(&policy, &request, &response(404, &[])));
    // Methods and Vary: *.
    let post = Request {
        method: "POST".to_owned(),
        ..get(URL, &[])
    };
    assert!(!policy::is_storable(
        &policy,
        &post,
        &ok(&[("Cache-Control", "max-age=5")])
    ));
    assert!(!policy::is_storable(
        &policy,
        &request,
        &ok(&[("Vary", "accept, *")])
    ));
}

#[test]
fn explicit_freshness_and_age() {
    let mut cache = cache();
    let request = get(URL, &[]);
    let sent = t(0);
    let received = t(2);
    let fields = [
        ("Date", date(t(0)).leak() as &str),
        ("Cache-Control", "max-age=100"),
        ("Age", "10"),
    ];
    assert!(cache.store(
        &request,
        &response(200, &fields),
        b"body".to_vec(),
        sent,
        received
    ));
    // Age: max(apparent 2, 10 + 2 delay) = 12, plus resident time.
    let Lookup::Fresh(entry) = cache.lookup(&request, t(50)) else {
        panic!()
    };
    assert_eq!(entry.age_seconds(t(50)), 60);
    assert_eq!(entry.body, b"body");
    // Stale at 88 + 12 = 100 seconds of age; no validators means a miss.
    assert_eq!(
        cache.lookup(&request, t(90)),
        Lookup::Miss {
            only_if_cached: false
        }
    );
    // Expires relative to Date.
    let mut cache = self::cache();
    let fields = [
        ("Date", date(t(0)).leak() as &str),
        ("Expires", date(t(30)).leak() as &str),
        ("ETag", "\"v1\""),
    ];
    cache.store(&request, &response(200, &fields), Vec::new(), t(0), t(0));
    assert!(matches!(cache.lookup(&request, t(29)), Lookup::Fresh(_)));
    assert!(matches!(
        cache.lookup(&request, t(30)),
        Lookup::Revalidate(..)
    ));
    // An invalid Expires is already expired; max-age beats Expires.
    let mut cache = self::cache();
    let fields = [("Expires", "0"), ("ETag", "\"v1\"")];
    cache.store(&request, &response(200, &fields), Vec::new(), t(0), t(0));
    assert!(matches!(
        cache.lookup(&request, t(0)),
        Lookup::Revalidate(..)
    ));
    let mut cache = self::cache();
    let fields = [("Expires", "0"), ("Cache-Control", "max-age=10")];
    cache.store(&request, &response(200, &fields), Vec::new(), t(0), t(0));
    assert!(matches!(cache.lookup(&request, t(5)), Lookup::Fresh(_)));
}

#[test]
fn shared_caches_use_s_maxage() {
    let shared = Policy {
        shared: true,
        ..Policy::default()
    };
    let entry = Entry {
        url: URL.to_owned(),
        status: 200,
        headers: headers(&[("Cache-Control", "max-age=10, s-maxage=100")]),
        body: Vec::new(),
        vary: Vec::new(),
        request_time: t(0),
        response_time: t(0),
    };
    assert_eq!(entry.freshness_lifetime(&shared), Duration::from_secs(100));
    assert_eq!(
        entry.freshness_lifetime(&Policy::default()),
        Duration::from_secs(10)
    );
}

#[test]
fn heuristic_freshness() {
    let request = get(URL, &[]);
    let fields = [
        ("Date", date(t(1000)).leak() as &str),
        ("Last-Modified", date(t(0)).leak() as &str),
    ];
    let mut cache = cache();
    cache.store(
        &request,
        &response(200, &fields),
        Vec::new(),
        t(1000),
        t(1000),
    );
    // 10% of 1000 seconds.
    assert!(matches!(cache.lookup(&request, t(1099)), Lookup::Fresh(_)));
    let Lookup::Revalidate(_, conditional) = cache.lookup(&request, t(1100)) else {
        panic!()
    };
    assert_eq!(
        conditional.get("if-modified-since"),
        Some(date(t(0)).as_str())
    );
    // Capped at a week.
    let entry = Entry {
        url: URL.to_owned(),
        status: 200,
        headers: headers(&[
            ("Date", date(t(100_000_000)).leak()),
            ("Last-Modified", date(t(0)).leak()),
        ]),
        body: Vec::new(),
        vary: Vec::new(),
        request_time: t(0),
        response_time: t(0),
    };
    assert_eq!(
        entry.freshness_lifetime(&Policy::default()),
        Duration::from_secs(7 * 86_400)
    );
    // Not for statuses that are not heuristically cacheable.
    let mut entry = entry;
    entry.status = 302;
    assert_eq!(entry.freshness_lifetime(&Policy::default()), Duration::ZERO);
}

#[test]
fn request_directives() {
    let mut cache = cache();
    let fields = [("Cache-Control", "max-age=100"), ("ETag", "\"e\"")];
    cache.store(
        &get(URL, &[]),
        &response(200, &fields),
        Vec::new(),
        t(0),
        t(0),
    );
    let at = t(50);
    let lookup = |cache: &mut HttpCache<MemoryStorage>, cc: &str| {
        cache.lookup(&get(URL, &[("Cache-Control", cc)]), at)
    };
    assert!(matches!(
        lookup(&mut cache, "no-cache"),
        Lookup::Revalidate(..)
    ));
    assert!(matches!(
        lookup(&mut cache, "max-age=40"),
        Lookup::Revalidate(..)
    ));
    assert!(matches!(lookup(&mut cache, "max-age=60"), Lookup::Fresh(_)));
    assert!(matches!(
        lookup(&mut cache, "min-fresh=60"),
        Lookup::Revalidate(..)
    ));
    assert!(matches!(
        lookup(&mut cache, "min-fresh=40"),
        Lookup::Fresh(_)
    ));
    // Pragma: no-cache without Cache-Control.
    assert!(matches!(
        cache.lookup(&get(URL, &[("Pragma", "no-cache")]), at),
        Lookup::Revalidate(..)
    ));
    // max-stale accepts stale entries.
    let late = t(130);
    assert!(matches!(
        cache.lookup(&get(URL, &[("Cache-Control", "max-stale=40")]), late),
        Lookup::Fresh(_)
    ));
    assert!(matches!(
        cache.lookup(&get(URL, &[("Cache-Control", "max-stale=20")]), late),
        Lookup::Revalidate(..)
    ));
    assert!(matches!(
        cache.lookup(&get(URL, &[("Cache-Control", "max-stale")]), late),
        Lookup::Fresh(_)
    ));
    // only-if-cached never goes to the network.
    assert_eq!(
        cache.lookup(&get(URL, &[("Cache-Control", "only-if-cached")]), late),
        Lookup::Miss {
            only_if_cached: true
        }
    );
    assert_eq!(
        cache.lookup(
            &get(
                "https://example.com/none",
                &[("Cache-Control", "only-if-cached")]
            ),
            at
        ),
        Lookup::Miss {
            only_if_cached: true
        }
    );
}

#[test]
fn response_directives_forbid_stale() {
    let mut cache = cache();
    let fields = [
        ("Cache-Control", "max-age=10, must-revalidate"),
        ("ETag", "\"e\""),
    ];
    cache.store(
        &get(URL, &[]),
        &response(200, &fields),
        Vec::new(),
        t(0),
        t(0),
    );
    let request = get(URL, &[("Cache-Control", "max-stale")]);
    assert!(matches!(
        cache.lookup(&request, t(20)),
        Lookup::Revalidate(..)
    ));
    // no-cache in the response always revalidates.
    let mut cache = self::cache();
    let fields = [
        ("Cache-Control", "max-age=1000, no-cache"),
        ("ETag", "\"e\""),
    ];
    cache.store(
        &get(URL, &[]),
        &response(200, &fields),
        Vec::new(),
        t(0),
        t(0),
    );
    assert!(matches!(
        cache.lookup(&get(URL, &[]), t(1)),
        Lookup::Revalidate(..)
    ));
}

#[test]
fn stale_while_revalidate_and_stale_if_error() {
    let mut cache = cache();
    let fields = [
        (
            "Cache-Control",
            "max-age=10, stale-while-revalidate=20, stale-if-error=100",
        ),
        ("ETag", "W/\"e\""),
    ];
    cache.store(
        &get(URL, &[]),
        &response(200, &fields),
        Vec::new(),
        t(0),
        t(0),
    );
    let Lookup::StaleWhileRevalidate(entry, conditional) = cache.lookup(&get(URL, &[]), t(25))
    else {
        panic!()
    };
    assert_eq!(conditional.get("if-none-match"), Some("W/\"e\""));
    assert!(matches!(
        cache.lookup(&get(URL, &[]), t(31)),
        Lookup::Revalidate(..)
    ));
    let policy = Policy::default();
    assert!(policy::usable_on_error(&policy, &entry, t(105)));
    assert!(!policy::usable_on_error(&policy, &entry, t(111)));
}

#[test]
fn vary_selects_variants() {
    let mut cache = cache();
    let english = get(
        URL,
        &[("Accept-Language", "en"), ("Accept-Encoding", "gzip,  br")],
    );
    let french = get(
        URL,
        &[("Accept-Language", "fr"), ("Accept-Encoding", "gzip, br")],
    );
    let fields = [
        ("Cache-Control", "max-age=100"),
        ("Vary", "Accept-Language, accept-encoding"),
    ];
    cache.store(
        &english,
        &response(200, &fields),
        b"hello".to_vec(),
        t(0),
        t(0),
    );
    cache.store(
        &french,
        &response(200, &fields),
        b"bonjour".to_vec(),
        t(0),
        t(0),
    );
    let Lookup::Fresh(entry) = cache.lookup(&english, t(1)) else {
        panic!()
    };
    assert_eq!(entry.body, b"hello");
    // Whitespace in list values is normalized.
    let Lookup::Fresh(entry) = cache.lookup(
        &get(
            URL,
            &[("Accept-Language", "fr"), ("Accept-Encoding", "gzip,br")],
        ),
        t(1),
    ) else {
        panic!()
    };
    assert_eq!(entry.body, b"bonjour");
    // An absent field matches only an absent field.
    assert_eq!(
        cache.lookup(&get(URL, &[("Accept-Language", "en")]), t(1)),
        Lookup::Miss {
            only_if_cached: false
        }
    );
    assert_eq!(
        cache.lookup(
            &get(
                URL,
                &[("Accept-Language", "de"), ("Accept-Encoding", "gzip, br")]
            ),
            t(1)
        ),
        Lookup::Miss {
            only_if_cached: false
        }
    );
    // Storing the same variant again replaces it.
    cache.store(
        &english,
        &response(200, &fields),
        b"hi".to_vec(),
        t(2),
        t(2),
    );
    assert_eq!(cache.storage().get(URL).len(), 2);
}

#[test]
fn revalidation_freshens_the_entry() {
    let mut cache = cache();
    let request = get(URL, &[]);
    let fields = [
        ("Cache-Control", "max-age=10"),
        ("ETag", "\"v1\""),
        ("Content-Type", "text/plain"),
        ("Content-Length", "4"),
        ("X-Old", "1"),
    ];
    cache.store(
        &request,
        &response(200, &fields),
        b"body".to_vec(),
        t(0),
        t(0),
    );
    let Lookup::Revalidate(entry, conditional) = cache.lookup(&request, t(20)) else {
        panic!()
    };
    assert_eq!(conditional.get("if-none-match"), Some("\"v1\""));
    let not_modified = response(
        304,
        &[
            ("Cache-Control", "max-age=60"),
            ("ETag", "\"v1\""),
            ("X-Old", "2"),
            ("Content-Length", "0"),
        ],
    );
    let served = cache
        .revalidated(&request, entry, &not_modified, t(20), t(21))
        .unwrap();
    assert_eq!(served.status, 200);
    assert_eq!(served.body, b"body");
    assert_eq!(served.headers.get("x-old"), Some("2"));
    assert_eq!(served.headers.get("content-length"), Some("4"));
    assert_eq!(served.headers.get("content-type"), Some("text/plain"));
    // Fresh again for 60 seconds from the new response time.
    assert!(matches!(cache.lookup(&request, t(78)), Lookup::Fresh(_)));
    assert!(matches!(
        cache.lookup(&request, t(82)),
        Lookup::Revalidate(..)
    ));
    // A 304 with a different ETag does not validate: the entry goes.
    let Lookup::Revalidate(entry, _) = cache.lookup(&request, t(82)) else {
        panic!()
    };
    let other = response(304, &[("ETag", "\"v2\"")]);
    assert!(
        cache
            .revalidated(&request, entry, &other, t(82), t(82))
            .is_none()
    );
    assert_eq!(
        cache.lookup(&request, t(82)),
        Lookup::Miss {
            only_if_cached: false
        }
    );
}

#[test]
fn last_modified_validation() {
    let entry = Entry {
        url: URL.to_owned(),
        status: 200,
        headers: headers(&[
            ("Last-Modified", "Sun, 06 Nov 1994 08:49:37 GMT"),
            ("Cache-Control", "max-age=0"),
        ]),
        body: Vec::new(),
        vary: Vec::new(),
        request_time: t(0),
        response_time: t(0),
    };
    assert!(policy::validates(&entry, &response(304, &[])));
    assert!(policy::validates(
        &entry,
        &response(304, &[("Last-Modified", "Sun, 06 Nov 1994 08:49:37 GMT")])
    ));
    assert!(!policy::validates(
        &entry,
        &response(304, &[("Last-Modified", "Mon, 07 Nov 1994 08:49:37 GMT")])
    ));
    assert!(!policy::validates(
        &entry,
        &response(304, &[("ETag", "\"x\"")])
    ));
    assert_eq!(
        policy::evaluate(&Policy::default(), &get(URL, &[]), &entry, t(0)),
        Decision::Revalidate(headers(&[(
            "If-Modified-Since",
            "Sun, 06 Nov 1994 08:49:37 GMT"
        )]))
    );
}

#[test]
fn unsafe_methods_invalidate() {
    let mut cache = cache();
    let fields = [("Cache-Control", "max-age=100")];
    for url in [URL, "https://example.com/b", "https://other.example/c"] {
        cache.store(
            &get(url, &[]),
            &response(200, &fields),
            Vec::new(),
            t(0),
            t(0),
        );
    }
    let post = Request {
        method: "POST".to_owned(),
        ..get(URL, &[])
    };
    let resolve = |value: &str| {
        Some(if value.starts_with("https://") {
            value.to_owned()
        } else {
            format!("https://example.com{value}")
        })
    };
    let same_origin = |a: &str, b: &str| a.split('/').nth(2) == b.split('/').nth(2);
    // An error response invalidates nothing.
    cache.invalidate(&post, &response(500, &[]), resolve, same_origin);
    assert!(matches!(
        cache.lookup(&get(URL, &[]), t(1)),
        Lookup::Fresh(_)
    ));
    let created = response(
        201,
        &[
            ("Location", "/b"),
            ("Content-Location", "https://other.example/c"),
        ],
    );
    cache.invalidate(&post, &created, resolve, same_origin);
    assert!(matches!(
        cache.lookup(&get(URL, &[]), t(1)),
        Lookup::Miss { .. }
    ));
    assert!(matches!(
        cache.lookup(&get("https://example.com/b", &[]), t(1)),
        Lookup::Miss { .. }
    ));
    // A different origin is left alone.
    assert!(matches!(
        cache.lookup(&get("https://other.example/c", &[]), t(1)),
        Lookup::Fresh(_)
    ));
}

/// An entry that has no room must not leave the older one, which it was to replace.
#[test]
fn memory_storage_drops_what_an_entry_without_room_replaces() {
    let entry = |body: Vec<u8>, language: &str| Entry {
        url: "https://a.test/".to_owned(),
        status: 200,
        headers: Headers::new(),
        body,
        vary: vec![("accept-language".to_owned(), Some(language.to_owned()))],
        request_time: t(0),
        response_time: t(0),
    };
    let mut storage = MemoryStorage::new(1_000);
    storage.put(entry(b"old".to_vec(), "en"));
    storage.put(entry(b"alt".to_vec(), "de"));
    storage.put(entry(vec![0; 2_000], "en"));
    assert_eq!(
        storage.get("https://a.test/"),
        [entry(b"alt".to_vec(), "de")]
    );
    storage.put(entry(vec![0; 2_000], "de"));
    assert!(storage.is_empty());
    assert_eq!(storage.size(), 0);
}

#[test]
fn memory_storage_evicts_least_recently_used() {
    let mut cache = HttpCache::new(MemoryStorage::new(3000), Policy::default());
    let fields = [("Cache-Control", "max-age=100")];
    for i in 0..3 {
        let url = format!("https://example.com/{i}");
        cache.store(
            &get(&url, &[]),
            &response(200, &fields),
            vec![0; 800],
            t(0),
            t(0),
        );
        assert!(cache.storage().size() <= 3000);
    }
    // Touch /0 so /1 is the least recently used, then add another.
    assert!(matches!(
        cache.lookup(&get("https://example.com/0", &[]), t(1)),
        Lookup::Fresh(_)
    ));
    cache.store(
        &get("https://example.com/3", &[]),
        &response(200, &fields),
        vec![0; 800],
        t(0),
        t(0),
    );
    assert!(matches!(
        cache.lookup(&get("https://example.com/0", &[]), t(1)),
        Lookup::Fresh(_)
    ));
    assert!(matches!(
        cache.lookup(&get("https://example.com/1", &[]), t(1)),
        Lookup::Miss { .. }
    ));
    // Entries larger than the whole storage are not stored.
    cache.store(
        &get("https://example.com/big", &[]),
        &response(200, &fields),
        vec![0; 5000],
        t(0),
        t(0),
    );
    assert!(matches!(
        cache.lookup(&get("https://example.com/big", &[]), t(1)),
        Lookup::Miss { .. }
    ));
    cache.storage().clear();
    assert_eq!(cache.storage().size(), 0);
}
