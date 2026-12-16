//! Publishing: the control messages on the wire, slugs, and a publisher
//! against a minimal relay on the simulated network.

use std::time::Duration;

use async_trait::async_trait;
use pretty_assertions::assert_eq;
use switchy_async::io::duplex;
use switchy_async::task::spawn;
use switchy_p2p::simulator::{SimEndpoint, SimEndpointConfig, simulate};
use switchy_p2p::{Connection as _, EndpointConfig, Incoming as _, SecretKey};

use super::*;
use crate::forward::{Destination, ForwardLimits, Refusal, Resolver};

/// A key that never changes, so the slugs it makes never do.
fn fixed(byte: u8) -> PeerId {
    SecretKey::from_bytes(&[byte; 32]).public()
}

// ---- The wire -------------------------------------------------------------------

#[test]
fn requests_never_show_their_secret() {
    let request = Request::Publish {
        name: "api".to_owned(),
        secret: encode_secret(&[7; SECRET_LEN]),
        token_len: None,
    };
    let shown = format!("{request:?}");
    assert!(!shown.contains("0707"), "{shown}");
    assert!(shown.contains("api"), "{shown}");
}

#[test]
fn long_tokens_extend_the_same_hash() {
    let scheme = SlugScheme::new();
    let host = SecretKey::generate().public();
    let short = scheme.slug("api", &host, &[1; SECRET_LEN]);
    let long = scheme.slug_with_token_len("api", &host, &[1; SECRET_LEN], LONG_TOKEN_LEN);
    assert_eq!(SlugScheme::token_len_of(&short), DEFAULT_TOKEN_LEN);
    assert_eq!(SlugScheme::token_len_of(&long), LONG_TOKEN_LEN);
    assert!(long.starts_with(&short));
    assert!(scheme.valid_token_len("api", LONG_TOKEN_LEN));
    assert!(!scheme.valid_token_len("api", DEFAULT_TOKEN_LEN - 1));
    assert!(!scheme.valid_token_len(&"a".repeat(DEFAULT_MAX_NAME), 23));
    assert!(scheme.valid_token_len(&"a".repeat(DEFAULT_MAX_NAME), 22));
}

#[test]
fn control_messages_are_a_length_and_json() {
    let config = PublishConfig::new();
    let framed = |json: &str| {
        let mut bytes = u32::try_from(json.len()).unwrap().to_be_bytes().to_vec();
        bytes.extend_from_slice(json.as_bytes());
        bytes
    };
    for (request, json) in [
        (
            Request::Publish {
                name: "api".to_owned(),
                secret: encode_secret(&[7; SECRET_LEN]),
                token_len: None,
            },
            r#"{"op":"publish","app":"api","secret":"07070707070707070707070707070707"}"#,
        ),
        (
            Request::Publish {
                name: "api".to_owned(),
                secret: encode_secret(&[7; SECRET_LEN]),
                token_len: Some(LONG_TOKEN_LEN),
            },
            r#"{"op":"publish","app":"api","secret":"07070707070707070707070707070707","token_len":20}"#,
        ),
        (
            Request::Withdraw {
                slug: "api-x".to_owned(),
            },
            r#"{"op":"withdraw","slug":"api-x"}"#,
        ),
    ] {
        assert_eq!(config.encode_message(&request).unwrap(), framed(json));
    }
    for (answer, json) in [
        (
            Answer::Published {
                slug: "api-x".to_owned(),
                url: "https://api-x.example.com/".to_owned(),
            },
            r#"{"answer":"published","slug":"api-x","url":"https://api-x.example.com/"}"#,
        ),
        (Answer::Withdrawn, r#"{"answer":"withdrawn"}"#),
        (
            Answer::Refused {
                reason: "no".to_owned(),
            },
            r#"{"answer":"refused","reason":"no"}"#,
        ),
    ] {
        assert_eq!(config.encode_message(&answer).unwrap(), framed(json));
    }
    let small = PublishConfig::new().with_max_message(8);
    assert_eq!(
        small.encode_message(&Answer::Withdrawn).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
}

#[test_log::test(switchy_async::test)]
async fn control_messages_read_back_until_the_stream_ends() {
    let config = PublishConfig::new();
    let (mut near, mut far) = duplex(4096);
    config
        .write_message(&mut near, &Answer::Withdrawn)
        .await
        .unwrap();
    near.write_all(&[0, 0, 0, 2, b'{', b'}']).await.unwrap();
    near.write_all(&u32::MAX.to_be_bytes()).await.unwrap();
    drop(near);
    assert_eq!(
        config.read_message::<_, Answer>(&mut far).await.unwrap(),
        Some(Answer::Withdrawn)
    );
    // JSON that is no answer, then a length past the limit.
    assert_eq!(
        config
            .read_message::<_, Answer>(&mut far)
            .await
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        config
            .read_message::<_, Answer>(&mut far)
            .await
            .unwrap_err()
            .kind(),
        io::ErrorKind::InvalidData
    );
    let (near, mut far) = duplex(64);
    drop(near);
    assert_eq!(
        config.read_message::<_, Answer>(&mut far).await.unwrap(),
        None
    );
}

#[test]
fn slugs_are_a_name_and_a_token_of_the_host_and_secret() {
    assert_eq!(base32(b"foobar"), "mzxw6ytboi");
    assert_eq!(base32(b""), "");
    let scheme = SlugScheme::new();
    let slug = scheme.slug("api", &fixed(1), &[7; SECRET_LEN]);
    assert_eq!(slug, "api-p3wkvtlbcuck");
    // Another host, another secret or another tag: another token.
    assert_ne!(scheme.slug("api", &fixed(2), &[7; SECRET_LEN]), slug);
    assert_ne!(scheme.slug("api", &fixed(1), &[8; SECRET_LEN]), slug);
    let tagged = SlugScheme::new().with_tag(b"example-v1\0".to_vec());
    assert_ne!(tagged.slug("api", &fixed(1), &[7; SECRET_LEN]), slug);
    // A longer token, cut to what the hash has.
    let long = SlugScheme::new().with_token_len(100);
    assert_eq!(long.token_len, MAX_TOKEN_LEN);
    assert_eq!(
        long.slug("api", &fixed(1), &[7; SECRET_LEN]).len(),
        4 + MAX_TOKEN_LEN
    );
    assert!(
        long.slug("api", &fixed(1), &[7; SECRET_LEN])
            .starts_with(&slug)
    );
    // The longest default slug is one DNS label.
    let longest = scheme.slug(&"a".repeat(DEFAULT_MAX_NAME), &fixed(1), &[0; SECRET_LEN]);
    assert_eq!(longest.len(), scheme.max_slug_len());
    assert!(longest.len() <= 63);
}

#[test]
fn names_and_secrets_are_checked() {
    let scheme = SlugScheme::new();
    for good in ["api", "a", "my-app2", &"x".repeat(DEFAULT_MAX_NAME)] {
        assert!(scheme.valid_name(good), "{good}");
    }
    for bad in [
        "",
        "API",
        "-api",
        "api-",
        "a.b",
        "a_b",
        "é",
        &"x".repeat(DEFAULT_MAX_NAME + 1),
    ] {
        assert!(!scheme.valid_name(bad), "{bad}");
    }
    assert!(!SlugScheme::new().with_max_name(2).valid_name("abc"));
    assert_eq!(
        decode_secret(&encode_secret(&[0xab; SECRET_LEN])),
        Some([0xab; SECRET_LEN])
    );
    assert_eq!(decode_secret("0707"), None);
    assert_eq!(decode_secret(&"zz".repeat(SECRET_LEN)), None);
    assert_ne!(generate_secret().unwrap(), generate_secret().unwrap());
}

// ---- A publisher and a relay ------------------------------------------------------

const PROTOCOL: &[u8] = b"publish-test/1";

fn config() -> PublishConfig {
    PublishConfig::new().with_protocol(PROTOCOL)
}

/// Answers `api` with an echo, and refuses everything else.
struct Echo;

#[async_trait]
impl Resolver for Echo {
    async fn resolve(&self, requester: &Requester, target: &[u8]) -> Result<Destination, Refusal> {
        assert_eq!(requester.route(), &ForwardRoute::Plain);
        if target != b"api-p3wkvtlbcuck" {
            return Err(Refusal::NotFound);
        }
        let (near, mut far) = duplex(4096);
        drop(spawn(async move {
            let mut buffer = Vec::new();
            far.read_to_end(&mut buffer).await.unwrap();
            far.write_all(&buffer).await.unwrap();
            far.shutdown().await.unwrap();
        }));
        Ok(Destination::stream(near))
    }
}

/// A relay that publishes the first request it reads (with `url`) and
/// answers every other one with `answers`, then asks the host for each of
/// `asks` and reports what came back.
fn minimal_relay(
    endpoint: SimEndpoint,
    asks: Vec<&'static [u8]>,
) -> switchy_async::task::JoinHandle<Vec<Result<Vec<u8>, Refusal>>> {
    spawn(async move {
        let connection = endpoint.accept().await.unwrap().accept().await.unwrap();
        let session = P2pSession::new(connection.clone());
        let (mut send, mut recv) = session.accept_bi().await.unwrap();
        let config = config();
        let mut asked = Vec::new();
        while let Some(request) = config.read_message::<_, Request>(&mut recv).await.unwrap() {
            let answer = match request {
                Request::Publish { name, secret, .. } if name == "api" => {
                    let secret = decode_secret(&secret).unwrap();
                    let slug = config.slugs.slug(&name, &connection.remote_id(), &secret);
                    Answer::Published {
                        url: format!("https://{slug}.example.com/"),
                        slug,
                    }
                }
                Request::Publish { .. } => Answer::Refused {
                    reason: "not that one".to_owned(),
                },
                Request::Withdraw { slug } if slug == "odd" => Answer::Refused {
                    reason: "odd".to_owned(),
                },
                Request::Withdraw { .. } => Answer::Withdrawn,
            };
            config.write_message(&mut send, &answer).await.unwrap();
            if matches!(answer, Answer::Withdrawn) {
                break;
            }
        }
        for target in asks {
            let (send, recv) = session.open_bi().await.unwrap();
            let stream = switchy_async::io::join(recv, send);
            match crate::forward::request(stream, target, &config.forward)
                .await
                .unwrap()
            {
                Ok(mut forwarded) => {
                    forwarded.stream.write_all(b"hello").await.unwrap();
                    forwarded.stream.shutdown().await.unwrap();
                    let mut echoed = Vec::new();
                    forwarded.stream.read_to_end(&mut echoed).await.unwrap();
                    asked.push(Ok(echoed));
                }
                Err(refusal) => asked.push(Err(refusal)),
            }
        }
        session.close(DONE, b"done");
        asked
    })
}

fn endpoint(node: &str, secret: SecretKey, protocols: Vec<Vec<u8>>) -> SimEndpoint {
    SimEndpoint::bind(SimEndpointConfig::new(
        node,
        EndpointConfig::new(secret).with_protocols(protocols),
    ))
    .unwrap()
}

#[test]
fn a_publisher_publishes_withdraws_and_answers_visitors() {
    simulate(91, || async {
        let relay_endpoint = endpoint("relay", SecretKey::generate(), vec![PROTOCOL.to_vec()]);
        let relay_addr = relay_endpoint.addr();
        let relay = minimal_relay(relay_endpoint, vec![b"api-p3wkvtlbcuck", b"web"]);
        let host = endpoint("host", SecretKey::from_bytes(&[1; 32]), Vec::new());
        let publisher = Publisher::connect(&host, &relay_addr, config(), Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(publisher.relay(), relay_addr.id);
        assert_eq!(
            publisher.publish("api", &[7; SECRET_LEN]).await.unwrap(),
            Ok(Published {
                slug: "api-p3wkvtlbcuck".to_owned(),
                url: "https://api-p3wkvtlbcuck.example.com/".to_owned(),
            })
        );
        assert_eq!(
            publisher.publish("web", &[7; SECRET_LEN]).await.unwrap(),
            Err("not that one".to_owned())
        );
        // Withdrawing takes whatever the relay answers.
        publisher.withdraw("odd").await.unwrap();
        publisher.withdraw("api-p3wkvtlbcuck").await.unwrap();
        assert!(!publisher.is_closed());
        let forwarding = Forwarding::new(Echo, config().forward, ForwardLimits::new());
        publisher.serve(&forwarding).await;
        assert_eq!(
            relay.await.unwrap(),
            vec![Ok(b"hello".to_vec()), Err(Refusal::NotFound)]
        );
        assert!(publisher.is_closed());
        assert_eq!(forwarding.report().opened, 1);
    });
}

#[test]
fn a_relay_answering_out_of_turn_or_closing_is_reported() {
    simulate(92, || async {
        let relay_endpoint = endpoint("relay", SecretKey::generate(), vec![PROTOCOL.to_vec()]);
        let relay_addr = relay_endpoint.addr();
        let answering = spawn(async move {
            let connection = relay_endpoint
                .accept()
                .await
                .unwrap()
                .accept()
                .await
                .unwrap();
            let session = P2pSession::new(connection);
            let (mut send, mut recv) = session.accept_bi().await.unwrap();
            let config = config();
            let _: Option<Request> = config.read_message(&mut recv).await.unwrap();
            config
                .write_message(&mut send, &Answer::Withdrawn)
                .await
                .unwrap();
            let _: Option<Request> = config.read_message(&mut recv).await.unwrap();
            send.shutdown().await.unwrap();
            session.closed().await;
        });
        let host = endpoint("host", SecretKey::generate(), Vec::new());
        let publisher = Publisher::connect(&host, &relay_addr, config(), Duration::from_secs(10))
            .await
            .unwrap();
        assert_eq!(
            publisher.publish("api", &[7; SECRET_LEN]).await.unwrap(),
            Err("the relay answered out of turn".to_owned())
        );
        let closed = publisher
            .publish("api", &[7; SECRET_LEN])
            .await
            .unwrap_err();
        assert_eq!(closed.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(closed.to_string(), "the relay closed the control stream");
        publisher.close();
        publisher.closed().await;
        answering.await.unwrap();
    });
}

#[test]
fn a_relay_refusing_the_protocol_is_an_error() {
    simulate(93, || async {
        // Nobody accepts this protocol at this address.
        let silent = endpoint("silent", SecretKey::generate(), vec![b"other/1".to_vec()]);
        let host = endpoint("host", SecretKey::generate(), Vec::new());
        let error = Publisher::connect(&host, &silent.addr(), config(), Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused, "{error}");
        assert!(
            error.to_string().starts_with("connect to the relay: "),
            "{error}"
        );
    });
}

#[test]
fn a_scheme_keeps_long_tokens_and_tokens_longer_than_its_own() {
    let scheme = SlugScheme::new();
    assert!(!scheme.keeps(DEFAULT_TOKEN_LEN));
    assert!(scheme.keeps(DEFAULT_TOKEN_LEN + 1));
    assert!(scheme.keeps(LONG_TOKEN_LEN));
    let long = SlugScheme::new().with_token_len(LONG_TOKEN_LEN);
    assert!(long.keeps(LONG_TOKEN_LEN));
    let unkept = SlugScheme::new().with_kept_token_len(MAX_TOKEN_LEN + 1);
    assert!(!unkept.keeps(DEFAULT_TOKEN_LEN));
    assert!(unkept.keeps(LONG_TOKEN_LEN));
}
