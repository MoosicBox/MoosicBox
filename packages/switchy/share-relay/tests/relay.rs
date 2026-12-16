//! A relay, hosts publishing through it, and visitors opening the links,
//! on loopback: iroh endpoints for hosts, TCP for visitors.

#![allow(clippy::unwrap_used)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use pretty_assertions::assert_eq;
use switchy_connect::forward::{
    Destination, ForwardLimits, Forwarding, Refusal, Requester, Resolver,
};
use switchy_connect::publish::{PublishConfig, Published, Publisher, SECRET_LEN, SlugScheme};
use switchy_p2p::iroh::IrohEndpoint;
use switchy_p2p::iroh::test_utils::{local_addr, local_config};
use switchy_p2p::{EndpointConfig, PeerAddr, SecretKey};
use switchy_share_relay::front::{
    BUSY_REASON, ClientAddr, DefaultSite, FrontLimits, Page, PageText, Screened, Site, Upstream,
    Visit, load_tls,
};
use switchy_share_relay::server::{Running, Server};
use switchy_share_relay::{HostLimits, PublicBase, ShareRelay};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const WAIT: Duration = Duration::from_secs(20);

/// An app answering every request with `body`.
async fn app(body: &'static str) -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut byte = [0; 1];
                while !head.ends_with(b"\r\n\r\n") && socket.read_exact(&mut byte).await.is_ok() {
                    head.push(byte[0]);
                }
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await;
            });
        }
    });
    address
}

/// Resolves the slugs in `live` to `app`, and refuses the rest.
struct Live {
    slugs: Mutex<Vec<String>>,
    app: SocketAddr,
}

#[async_trait]
impl Resolver for Live {
    async fn resolve(&self, _: &Requester, target: &[u8]) -> Result<Destination, Refusal> {
        let target = String::from_utf8_lossy(target).into_owned();
        if !self.slugs.lock().unwrap().contains(&target) {
            return Err(Refusal::NotFound);
        }
        tokio::net::TcpStream::connect(self.app)
            .await
            .map(Destination::stream)
            .map_err(|error| Refusal::Unavailable(error.to_string()))
    }
}

/// An app that accepts connections and never answers or closes them.
async fn silent_app() -> SocketAddr {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });
    address
}

struct Host {
    publisher: Arc<Publisher>,
    live: Arc<Live>,
    _endpoint: IrohEndpoint,
}

impl Host {
    /// A host keyed `secret`, connected to the relay at `relay` and
    /// answering visitors.
    async fn connect(
        relay: &PeerAddr,
        config: &PublishConfig,
        secret: SecretKey,
        body: &'static str,
    ) -> Self {
        Self::connect_to(relay, config, secret, app(body).await).await
    }

    /// [`Self::connect`], visitors reaching the app at `app`.
    async fn connect_to(
        relay: &PeerAddr,
        config: &PublishConfig,
        secret: SecretKey,
        app: SocketAddr,
    ) -> Self {
        let endpoint = IrohEndpoint::bind(&switchy_p2p::iroh::IrohConfig {
            base: EndpointConfig::new(secret),
            ..local_config(Vec::new())
        })
        .await
        .unwrap();
        let publisher = Arc::new(
            Publisher::connect(&endpoint, relay, config.clone(), WAIT)
                .await
                .unwrap(),
        );
        let live = Arc::new(Live {
            slugs: Mutex::default(),
            app,
        });
        let forwarding = Forwarding::shared(
            Arc::clone(&live) as Arc<dyn Resolver>,
            config.forward.clone(),
            ForwardLimits::new(),
        );
        let serving = Arc::clone(&publisher);
        tokio::spawn(async move { serving.serve(&forwarding).await });
        Self {
            publisher,
            live,
            _endpoint: endpoint,
        }
    }

    /// Publish `name` with `secret` and let visitors reach it.
    async fn share(&self, name: &str, secret: u8) -> Published {
        let published = self
            .publisher
            .publish(name, &[secret; SECRET_LEN])
            .await
            .unwrap()
            .unwrap();
        self.live.slugs.lock().unwrap().push(published.slug.clone());
        published
    }
}

/// A relay with `site`, its links `http://<slug>.share.localhost:<port>/`.
async fn relay(
    config: &PublishConfig,
    site: Arc<dyn Site>,
) -> (Running<IrohEndpoint>, PeerAddr, PublicBase) {
    relay_with(config, site, FrontLimits::new()).await
}

/// [`relay`], its front bounded by `limits`.
async fn relay_with(
    config: &PublishConfig,
    site: Arc<dyn Site>,
    limits: FrontLimits,
) -> (Running<IrohEndpoint>, PeerAddr, PublicBase) {
    let endpoint = IrohEndpoint::bind(&local_config(vec![config.protocol.clone()]))
        .await
        .unwrap();
    let address = local_addr(&endpoint);
    let listener = switchy_tcp::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let links =
        PublicBase::new("http", "share.localhost").with_port(listener.local_addr().unwrap().port());
    let relay = ShareRelay::new(links.clone(), config.clone());
    let running = Server::new(relay, site)
        .with_limits(limits)
        .start(endpoint, listener)
        .unwrap();
    (running, address, links)
}

/// `GET /` for `host` through the front at `front`, with `extra` headers.
async fn get(front: SocketAddr, host: &str, extra: &str) -> String {
    let mut stream = tokio::net::TcpStream::connect(front).await.unwrap();
    stream
        .write_all(
            format!("GET / HTTP/1.1\r\nHost: {host}\r\n{extra}Connection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
    let mut response = String::new();
    tokio::time::timeout(WAIT, stream.read_to_string(&mut response))
        .await
        .expect("the relay answered")
        .unwrap();
    response
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + WAIT;
    while !done() {
        assert!(tokio::time::Instant::now() < deadline, "{what}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_published_app_is_reached_by_its_link_until_withdrawn_or_offline() {
    let config = PublishConfig::new();
    let (running, address, links) = relay(&config, Arc::new(DefaultSite::default())).await;
    let front = running.http_addr();
    let key = SecretKey::generate();
    let host = Host::connect(&address, &config, key.clone(), "hello").await;
    let published = host.share("api", 7).await;
    assert_eq!(
        published.slug,
        SlugScheme::new().slug("api", &key.public(), &[7; SECRET_LEN])
    );
    assert_eq!(published.url, links.url(&published.slug));
    let name = links.host_name(&published.slug);
    let visited = get(front, &name, "").await;
    assert!(visited.starts_with("HTTP/1.1 200 OK"), "{visited}");
    assert!(visited.ends_with("hello"), "{visited}");
    // Many visitors, one connection.
    for _ in 0..3 {
        assert!(
            get(front, &format!("{name}:{}", front.port()), "")
                .await
                .ends_with("hello")
        );
    }
    // The bare domain lists nothing; an unknown slug is not found.
    let index = get(front, "share.localhost", "").await;
    assert!(index.starts_with("HTTP/1.1 200 OK"), "{index}");
    assert!(!index.contains(&published.slug), "{index}");
    let unknown = get(front, "api-aaaaaaaaaaaa.share.localhost", "").await;
    assert!(unknown.starts_with("HTTP/1.1 404"), "{unknown}");

    // Another host publishing the same name with the same secret gets
    // another slug; withdrawing someone else's slug does nothing.
    let other = Host::connect(&address, &config, SecretKey::generate(), "other").await;
    let theirs = other.share("api", 7).await;
    assert_ne!(theirs.slug, published.slug);
    other.publisher.withdraw(&published.slug).await.unwrap();
    assert_eq!(running.relay().len(), 2);
    assert!(get(front, &name, "").await.ends_with("hello"));

    // The host decides what a slug reaches, every time.
    host.live.slugs.lock().unwrap().clear();
    assert!(get(front, &name, "").await.starts_with("HTTP/1.1 404"));
    host.live.slugs.lock().unwrap().push(published.slug.clone());

    // After a reconnect, publishing again keeps the link.
    host.publisher.close();
    until("the slug outlived its host", || running.relay().len() == 1).await;
    assert!(get(front, &name, "").await.starts_with("HTTP/1.1 404"));
    let again = Host::connect(&address, &config, key, "hello again").await;
    assert_eq!(again.share("api", 7).await, published);
    assert!(get(front, &name, "").await.ends_with("hello again"));

    again.publisher.withdraw(&published.slug).await.unwrap();
    assert!(get(front, &name, "").await.starts_with("HTTP/1.1 404"));
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn publishes_are_checked_and_blocked_hosts_refused() {
    let config = PublishConfig::new().with_max_per_host(2).with_slugs(
        SlugScheme::new()
            .with_tag(b"test-v1\0".to_vec())
            .with_max_name(8),
    );
    let root = std::env::temp_dir().join(format!(
        "switchy-share-relay-{}",
        SecretKey::generate().public()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let blocklist = root.join("blocked.txt");
    let endpoint = IrohEndpoint::bind(&local_config(vec![config.protocol.clone()]))
        .await
        .unwrap();
    let address = local_addr(&endpoint);
    let listener = switchy_tcp::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay = ShareRelay::new(PublicBase::new("https", "share.localhost"), config.clone());
    let running = Server::new(relay, Arc::new(DefaultSite::default()))
        .with_blocklist(&blocklist, Duration::from_millis(50))
        .start(endpoint, listener)
        .unwrap();
    let key = SecretKey::generate();
    let host = Host::connect(&address, &config, key.clone(), "x").await;
    let refused = |reason: &str| Err(reason.to_owned());
    let publish = |name: &'static str, secret: [u8; SECRET_LEN]| {
        let publisher = Arc::clone(&host.publisher);
        async move {
            publisher
                .publish(name, &secret)
                .await
                .unwrap()
                .map(|published| published.url)
        }
    };
    assert!(
        publish("one", [1; SECRET_LEN])
            .await
            .unwrap()
            .starts_with("https://one-")
    );
    assert_eq!(
        publish("longer-name", [1; SECRET_LEN]).await,
        refused("an app name is 1 to 8 lowercase letters, digits and hyphens")
    );
    assert!(publish("two", [1; SECRET_LEN]).await.is_ok());
    assert_eq!(
        publish("three", [1; SECRET_LEN]).await,
        refused("this host shares as many apps as the relay allows")
    );
    // Publishing again what it has is no new slug.
    assert!(publish("one", [1; SECRET_LEN]).await.is_ok());

    std::fs::write(&blocklist, format!("# reports\n{}\n", key.public())).unwrap();
    until("the blocklist was read", || {
        running.relay().is_blocked(&key.public())
    })
    .await;
    assert!(running.relay().is_empty());
    assert_eq!(
        publish("one", [1; SECRET_LEN]).await,
        refused("this relay doesn't carry this machine's shares")
    );
    std::fs::write(&blocklist, "").unwrap();
    until("the blocklist was read again", || {
        !running.relay().is_blocked(&key.public())
    })
    .await;
    assert!(publish("one", [1; SECRET_LEN]).await.is_ok());
    running.stop().await;
    std::fs::remove_dir_all(&root).unwrap();
}

/// A site that routes only slugs starting with `ok-`, answers `/notice`
/// itself, uppercases responses, and has its own not-found page.
struct Custom;

/// Uppercases everything the app sends back.
struct Marked {
    inner: Upstream,
}

impl switchy_async::io::AsyncRead for Marked {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut switchy_async::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let before = buf.filled().len();
        let polled = std::pin::Pin::new(&mut self.inner).poll_read(cx, buf);
        buf.filled_mut()[before..].make_ascii_uppercase();
        polled
    }
}

impl switchy_async::io::AsyncWrite for Marked {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        data: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.inner).poll_write(cx, data)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl Site for Custom {
    fn accepts(&self, slug: &str) -> bool {
        slug.starts_with("ok-")
    }

    fn screen(&self, visit: &Visit<'_>, head: &[u8]) -> Screened {
        if head.starts_with(b"GET /notice ") {
            let body = format!("notice for {}", visit.slug);
            return Screened::Answer(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                )
                .into_bytes(),
            );
        }
        Screened::Pass(None)
    }

    fn wrap(&self, _visit: &Visit<'_>, upstream: Upstream) -> Upstream {
        Box::new(Marked { inner: upstream })
    }

    fn page(&self, page: &Page<'_>) -> PageText {
        match page {
            Page::NotFound { host } => PageText::new("Gone", format!("<p>{host} is gone</p>")),
            page => switchy_share_relay::front::default_page(page, Some("ops@example.com")),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_site_routes_screens_wraps_and_words_the_pages() {
    let config = PublishConfig::new();
    let (running, address, links) = relay(&config, Arc::new(Custom)).await;
    let front = running.http_addr();
    let host = Host::connect(&address, &config, SecretKey::generate(), "wrapped").await;
    let ok = host.share("ok", 1).await;
    let other = host.share("other", 1).await;
    let name = links.host_name(&ok.slug);

    let wrapped = get(front, &name, "").await;
    assert!(
        wrapped.starts_with("HTTP/1.1 200 OK\r\nCONTENT-LENGTH: 7"),
        "{wrapped}"
    );
    assert!(wrapped.ends_with("WRAPPED"), "{wrapped}");
    let mut stream = tokio::net::TcpStream::connect(front).await.unwrap();
    stream
        .write_all(format!("GET /notice HTTP/1.1\r\nHost: {name}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut notice = String::new();
    stream.read_to_string(&mut notice).await.unwrap();
    assert!(
        notice.ends_with(&format!("notice for {}", ok.slug)),
        "{notice}"
    );
    // A slug the site doesn't take is the index, with its contact.
    let index = get(front, &links.host_name(&other.slug), "").await;
    assert!(index.contains("mailto:ops@example.com"), "{index}");
    let gone = get(front, "ok-aaaaaaaaaaaa.share.localhost", "").await;
    assert!(gone.starts_with("HTTP/1.1 404 Not Found"), "{gone}");
    assert!(
        gone.contains("<p>ok-aaaaaaaaaaaa.share.localhost is gone</p>"),
        "{gone}"
    );
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn one_port_serves_https_and_http() {
    use switchy_rustls::rustls;
    let root = std::env::temp_dir().join(format!(
        "switchy-share-relay-tls-{}",
        SecretKey::generate().public()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let certified =
        rcgen::generate_simple_self_signed(vec!["*.share.localhost".to_owned()]).unwrap();
    std::fs::write(root.join("cert.pem"), certified.cert.pem()).unwrap();
    std::fs::write(root.join("key.pem"), certified.signing_key.serialize_pem()).unwrap();
    let tls = load_tls(&root.join("cert.pem"), &root.join("key.pem")).unwrap();

    let config = PublishConfig::new();
    let endpoint = IrohEndpoint::bind(&local_config(vec![config.protocol.clone()]))
        .await
        .unwrap();
    let address = local_addr(&endpoint);
    let listener = switchy_tcp::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let links = PublicBase::new("https", "share.localhost");
    let relay = ShareRelay::new(links.clone(), config.clone());
    let running = Server::new(relay, Arc::new(DefaultSite::default()))
        .with_tls(tls)
        .start(endpoint, listener)
        .unwrap();
    let front = running.http_addr();
    let host = Host::connect(&address, &config, SecretKey::generate(), "over tls").await;
    let published = host.share("api", 1).await;
    let name = links.host_name(&published.slug);

    let mut roots = rustls::RootCertStore::empty();
    roots.add(certified.cert.der().clone()).unwrap();
    let client = Arc::new(
        rustls::ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth(),
    );
    let tcp = tokio::net::TcpStream::connect(front).await.unwrap();
    let server_name = rustls::pki_types::ServerName::try_from(name.clone()).unwrap();
    let mut stream = switchy_rustls::connect(client, server_name, tcp)
        .await
        .unwrap();
    stream
        .write_all(
            format!("GET / HTTP/1.1\r\nHost: {name}\r\nConnection: close\r\n\r\n").as_bytes(),
        )
        .await
        .unwrap();
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response).await;
    let response = String::from_utf8(response).unwrap();
    assert!(response.ends_with("over tls"), "{response}");
    // The same port still speaks plain HTTP.
    assert!(get(front, &name, "").await.ends_with("over tls"));
    running.stop().await;
    std::fs::remove_dir_all(&root).unwrap();
}

/// Read what `stream` sends until it closes, within [`WAIT`].
async fn rest(stream: &mut tokio::net::TcpStream) -> String {
    let mut rest = Vec::new();
    tokio::time::timeout(WAIT, stream.read_to_end(&mut rest))
        .await
        .expect("the relay closed the connection")
        .unwrap();
    String::from_utf8(rest).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn slow_crowded_and_idle_visitors_are_bounded() {
    let config = PublishConfig::new();
    let limits = FrontLimits::new()
        .with_head_timeout(Duration::from_millis(400))
        .with_max_pending(2)
        .with_max_per_slug(1)
        .with_idle_timeout(Some(Duration::from_millis(400)));
    let (running, address, links) =
        relay_with(&config, Arc::new(DefaultSite::default()), limits).await;
    let front = running.http_addr();

    // A visitor that never finishes its head is closed, unanswered.
    let mut silent = tokio::net::TcpStream::connect(front).await.unwrap();
    let mut partial = tokio::net::TcpStream::connect(front).await.unwrap();
    partial.write_all(b"GET / HTTP/1.1\r\n").await.unwrap();
    // With both waiting, a third has no room: answered 503 at once.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let crowded = get(front, "share.localhost", "").await;
    assert!(
        crowded.starts_with("HTTP/1.1 503 Service Unavailable"),
        "{crowded}"
    );
    assert_eq!(rest(&mut silent).await, "");
    assert_eq!(rest(&mut partial).await, "");
    // Room again once they are gone.
    assert!(
        get(front, "share.localhost", "")
            .await
            .starts_with("HTTP/1.1 200")
    );

    // One connection relayed to a slug at a time; an idle one is closed.
    let host = Host::connect_to(&address, &config, SecretKey::generate(), silent_app().await).await;
    let published = host.share("api", 1).await;
    let name = links.host_name(&published.slug);
    let mut first = tokio::net::TcpStream::connect(front).await.unwrap();
    first
        .write_all(format!("GET / HTTP/1.1\r\nHost: {name}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    // Let the relay open the first visit's stream.
    tokio::time::sleep(Duration::from_millis(150)).await;
    let busy = get(front, &name, "").await;
    assert!(busy.starts_with("HTTP/1.1 502"), "{busy}");
    assert!(busy.contains(BUSY_REASON), "{busy}");
    assert_eq!(rest(&mut first).await, "");
    let mut again = tokio::net::TcpStream::connect(front).await.unwrap();
    again
        .write_all(format!("GET / HTTP/1.1\r\nHost: {name}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    assert_eq!(rest(&mut again).await, "");
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_host_has_one_live_connection_and_must_speak_soon() {
    let config = PublishConfig::new();
    let endpoint = IrohEndpoint::bind(&local_config(vec![config.protocol.clone()]))
        .await
        .unwrap();
    let address = local_addr(&endpoint);
    let listener = switchy_tcp::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let links =
        PublicBase::new("http", "share.localhost").with_port(listener.local_addr().unwrap().port());
    let relay = ShareRelay::with_limits(
        links.clone(),
        config.clone(),
        HostLimits::new().with_control_timeout(Duration::from_millis(500)),
    );
    let running = Server::new(relay, Arc::new(DefaultSite::default()))
        .start(endpoint, listener)
        .unwrap();
    let front = running.http_addr();

    // The same host connecting again replaces its older connection, whose
    // slugs go offline; publishing again on the new one brings them back.
    let key = SecretKey::generate();
    let first = Host::connect(&address, &config, key.clone(), "first").await;
    let published = first.share("api", 1).await;
    let second = Host::connect(&address, &config, key, "second").await;
    let again = second.share("api", 1).await;
    assert_eq!(again, published);
    until("the older connection closed", || {
        first.publisher.is_closed()
    })
    .await;
    let name = links.host_name(&published.slug);
    assert!(get(front, &name, "").await.ends_with("second"));
    assert_eq!(running.relay().len(), 1);

    // A host that never opens its control stream is let go.
    let idle = Host::connect(&address, &config, SecretKey::generate(), "idle").await;
    until("the silent host was closed", || idle.publisher.is_closed()).await;
    running.stop().await;
}

/// A secret that makes `host` the slug `slug` of `name` with tokens of
/// `token_len` characters, found by search (feasible for tiny tokens).
fn grind(
    scheme: &SlugScheme,
    name: &str,
    host: &switchy_p2p::PeerId,
    token_len: usize,
    slug: &str,
) -> [u8; SECRET_LEN] {
    for a in 0..=u8::MAX {
        for b in 0..=u8::MAX {
            let mut secret = [0; SECRET_LEN];
            secret[0] = a;
            secret[1] = b;
            if scheme.slug_with_token_len(name, host, &secret, token_len) == slug {
                return secret;
            }
        }
    }
    panic!("no secret makes {slug}");
}

#[tokio::test(flavor = "multi_thread")]
async fn long_tokens_stay_their_makers() {
    // One-character tokens, so a slug can be found by search.
    let scheme = SlugScheme::new().with_token_len(1);
    let config = PublishConfig::new().with_slugs(scheme.clone());
    let (running, address, _links) = relay(&config, Arc::new(DefaultSite::default())).await;
    let maker_key = SecretKey::generate();
    let maker = Host::connect(&address, &config, maker_key.clone(), "maker").await;
    let other_key = SecretKey::generate();
    let other = Host::connect(&address, &config, other_key.clone(), "other").await;

    // A short token's slug goes to the newest publish, as it always has.
    let short = maker
        .publisher
        .publish("api", &[1; SECRET_LEN])
        .await
        .unwrap()
        .unwrap();
    let found = grind(&scheme, "api", &other_key.public(), 1, &short.slug);
    let taken = other
        .publisher
        .publish("api", &found)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(taken.slug, short.slug);

    // A long one stays its maker's.
    let long = maker
        .publisher
        .publish_with_token_len("api", &[2; SECRET_LEN], 2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(long.slug.len(), "api-".len() + 2);
    let found = grind(&scheme, "api", &other_key.public(), 2, &long.slug);
    assert_eq!(
        other
            .publisher
            .publish_with_token_len("api", &found, 2)
            .await
            .unwrap(),
        Err("another machine shares at that link".to_owned())
    );
    // Its maker publishes it again as ever.
    assert_eq!(
        maker
            .publisher
            .publish_with_token_len("api", &[2; SECRET_LEN], 2)
            .await
            .unwrap(),
        Ok(long)
    );
    // Token lengths that make no slug are refused.
    assert_eq!(
        maker
            .publisher
            .publish_with_token_len("api", &[2; SECRET_LEN], 60)
            .await
            .unwrap(),
        Err("that token length makes no valid link for this name".to_owned())
    );
    running.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_scheme_with_long_tokens_keeps_every_slug_its_makers() {
    // Every token is at least the kept length (two characters here, so a
    // slug can be found by search), so even default-length ones stay put.
    let scheme = SlugScheme::new().with_token_len(2).with_kept_token_len(2);
    let config = PublishConfig::new().with_slugs(scheme.clone());
    let (running, address, _links) = relay(&config, Arc::new(DefaultSite::default())).await;
    let maker = Host::connect(&address, &config, SecretKey::generate(), "maker").await;
    let other_key = SecretKey::generate();
    let other = Host::connect(&address, &config, other_key.clone(), "other").await;

    let published = maker
        .publisher
        .publish("api", &[1; SECRET_LEN])
        .await
        .unwrap()
        .unwrap();
    let found = grind(&scheme, "api", &other_key.public(), 2, &published.slug);
    assert_eq!(
        other.publisher.publish("api", &found).await.unwrap(),
        Err("another machine shares at that link".to_owned())
    );
    assert_eq!(
        maker
            .publisher
            .publish("api", &[1; SECRET_LEN])
            .await
            .unwrap(),
        Ok(published)
    );
    running.stop().await;
}

/// Answers every request with where its visitor came from.
struct Peers;

impl Site for Peers {
    fn screen(&self, visit: &Visit<'_>, _head: &[u8]) -> Screened {
        let body = format!("{:?}", visit.peer);
        Screened::Answer(
            format!(
                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n{body}",
                body.len()
            )
            .into_bytes(),
        )
    }
}

/// A relay whose front reads visitors' addresses as `client_addr` says.
async fn front_reading(client_addr: ClientAddr) -> Running<IrohEndpoint> {
    let config = PublishConfig::new();
    let endpoint = IrohEndpoint::bind(&local_config(vec![config.protocol.clone()]))
        .await
        .unwrap();
    let listener = switchy_tcp::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay = ShareRelay::new(PublicBase::new("http", "share.localhost"), config);
    Server::new(relay, Arc::new(Peers))
        .with_client_addr(client_addr)
        .start(endpoint, listener)
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn visits_carry_where_the_visitor_came_from() {
    // The connection's own peer, by default.
    let running = front_reading(ClientAddr::Socket).await;
    let mut stream = tokio::net::TcpStream::connect(running.http_addr())
        .await
        .unwrap();
    let local = stream.local_addr().unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: x.share.localhost\r\nX-Client-IP: 1.2.3.4\r\n\r\n")
        .await
        .unwrap();
    assert!(rest(&mut stream).await.ends_with(&format!("Some({local})")));
    running.stop().await;

    // A trusted proxy's header.
    let running = front_reading(ClientAddr::Header("x-client-ip".to_owned())).await;
    let named = get(
        running.http_addr(),
        "x.share.localhost",
        "X-Client-IP: 203.0.113.9\r\n",
    )
    .await;
    assert!(named.ends_with("Some(203.0.113.9:0)"), "{named}");
    let unnamed = get(running.http_addr(), "x.share.localhost", "").await;
    assert!(unnamed.ends_with("None"), "{unnamed}");
    running.stop().await;

    // A PROXY protocol header.
    let running = front_reading(ClientAddr::ProxyProtocol).await;
    let mut stream = tokio::net::TcpStream::connect(running.http_addr())
        .await
        .unwrap();
    stream
        .write_all(
            b"PROXY TCP4 198.51.100.7 10.0.0.1 40000 80\r\n\
              GET / HTTP/1.1\r\nHost: x.share.localhost\r\n\r\n",
        )
        .await
        .unwrap();
    assert!(
        rest(&mut stream)
            .await
            .ends_with("Some(198.51.100.7:40000)")
    );
    // Without one, nothing is answered: the connection is closed (reset,
    // with the request unread).
    let mut stream = tokio::net::TcpStream::connect(running.http_addr())
        .await
        .unwrap();
    stream
        .write_all(b"GET / HTTP/1.1\r\nHost: x.share.localhost\r\n\r\n")
        .await
        .unwrap();
    let mut answer = Vec::new();
    let read = tokio::time::timeout(WAIT, stream.read_to_end(&mut answer))
        .await
        .expect("the relay closed the connection");
    assert!(read.is_err() || answer.is_empty(), "{answer:?}");
    running.stop().await;
}
