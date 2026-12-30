//! Every backend speaks to every other, over a network that loses, delays, doubles, reorders and
//! damages datagrams. There are no sockets, and time is made up.
#![cfg(not(feature = "simulator"))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use pretty_assertions::assert_eq;
use switchy_quic::core::{Closed, Core, Direction, Event, Id, ReadError, StreamEvent, WriteError};
use switchy_quic::{Backend, Config, EndpointConfig};

const NAME: &str = "server.test";

const BACKENDS: &[Backend] = &[
    Backend::Ours,
    #[cfg(feature = "quinn")]
    Backend::Quinn,
    #[cfg(feature = "noq")]
    Backend::Noq,
];

fn tls() -> (Arc<rustls::ClientConfig>, Arc<rustls::ServerConfig>) {
    static CONFIGS: OnceLock<(Arc<rustls::ClientConfig>, Arc<rustls::ServerConfig>)> =
        OnceLock::new();
    CONFIGS
        .get_or_init(|| {
            let made = rcgen::generate_simple_self_signed([NAME.to_owned()]).unwrap();
            let certificate = made.cert.der().clone();
            let key = made.signing_key.serialize_der().try_into().unwrap();
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut server = rustls::ServerConfig::builder_with_provider(provider.clone())
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(vec![certificate.clone()], key)
                .unwrap();
            server.alpn_protocols = vec![b"test".to_vec()];
            let mut roots = rustls::RootCertStore::empty();
            roots.add(certificate).unwrap();
            let mut client = rustls::ClientConfig::builder_with_provider(provider)
                .with_protocol_versions(&[&rustls::version::TLS13])
                .unwrap()
                .with_root_certificates(roots)
                .with_no_client_auth();
            client.alpn_protocols = vec![b"other".to_vec(), b"test".to_vec()];
            (Arc::new(client), Arc::new(server))
        })
        .clone()
}

fn client(backend: Backend) -> EndpointConfig {
    EndpointConfig {
        backend,
        ..EndpointConfig::client(tls().0)
    }
}

fn server(backend: Backend) -> EndpointConfig {
    EndpointConfig {
        backend,
        ..EndpointConfig::server(tls().1)
    }
}

struct Random(u64);

impl Random {
    const fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    /// Whether something that happens to `percent` of a hundred does.
    const fn happens(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

/// What the network does to datagrams, in percent.
#[derive(Debug, Clone, Copy, Default)]
struct Faults {
    lost: u64,
    doubled: u64,
    late: u64,
    damaged: u64,
}

struct Net {
    now: Instant,
    start: Instant,
    /// The client's end and the server's.
    ends: [Box<dyn Core>; 2],
    addresses: [SocketAddr; 2],
    flying: BTreeMap<(Instant, u64), (usize, Vec<u8>)>,
    count: u64,
    bytes: u64,
    delay: Duration,
    faults: Faults,
    random: Random,
    events: [VecDeque<(Id, Event)>; 2],
    /// Each datagram sent: from which end, and how long.
    sizes: Vec<(usize, usize)>,
}

impl Net {
    fn new(client: &EndpointConfig, server: &EndpointConfig, faults: Faults, seed: u64) -> Self {
        let now = Instant::now();
        Self {
            now,
            start: now,
            ends: [client.core().unwrap(), server.core().unwrap()],
            addresses: ["10.0.0.1:1000", "10.0.0.2:443"].map(|it| it.parse().unwrap()),
            flying: BTreeMap::new(),
            count: 0,
            bytes: 0,
            delay: Duration::from_millis(20),
            faults,
            random: Random(seed),
            events: [VecDeque::new(), VecDeque::new()],
            sizes: Vec::new(),
        }
    }

    fn connect(&mut self) -> Id {
        self.ends[0]
            .connect(self.now, self.addresses[1], NAME)
            .unwrap()
    }

    fn send(&mut self) {
        let mut out = Vec::new();
        for end in 0..2 {
            while let Some(to) = self.ends[end].transmit(self.now, &mut out) {
                assert_eq!(to, self.addresses[1 - end]);
                self.sizes.push((end, out.len()));
                self.bytes += out.len() as u64;
                if self.random.happens(self.faults.lost) {
                    continue;
                }
                let copies = 1 + usize::from(self.random.happens(self.faults.doubled));
                for _ in 0..copies {
                    let mut datagram = out.clone();
                    if self.random.happens(self.faults.damaged) {
                        let at = usize::try_from(self.random.next()).unwrap() % datagram.len();
                        datagram[at] ^= 1 << (self.random.next() % 8);
                    }
                    let late = if self.random.happens(self.faults.late) {
                        self.delay / 2
                    } else {
                        Duration::ZERO
                    };
                    let time = self.now + self.delay + late;
                    self.count += 1;
                    self.flying.insert((time, self.count), (1 - end, datagram));
                }
            }
            while let Some(event) = self.ends[end].event() {
                self.events[end].push_back(event);
            }
        }
    }

    /// Go on to the next thing that happens. Returns whether there is one.
    fn step(&mut self) -> bool {
        self.send();
        let arrival = self.flying.first_key_value().map(|((time, _), _)| *time);
        let next = [self.ends[0].timeout(), self.ends[1].timeout(), arrival]
            .into_iter()
            .flatten()
            .min();
        let Some(next) = next else {
            return false;
        };
        self.now = self.now.max(next);
        while let Some(first) = self.flying.first_entry()
            && first.key().0 <= self.now
        {
            let (end, mut datagram) = first.remove();
            let from = self.addresses[1 - end];
            self.ends[end].receive(self.now, from, &mut datagram);
        }
        for end in &mut self.ends {
            if end.timeout().is_some_and(|time| time <= self.now) {
                end.on_timeout(self.now);
            }
        }
        self.send();
        true
    }

    /// Go on until `end` has an event that `wanted` takes. Others are lost.
    fn until<T>(&mut self, end: usize, mut wanted: impl FnMut(Id, &Event) -> Option<T>) -> T {
        loop {
            while let Some((id, event)) = self.events[end].pop_front() {
                if let Some(found) = wanted(id, &event) {
                    return found;
                }
            }
            assert!(self.step(), "nothing happens any more");
            assert!(
                self.elapsed() < Duration::from_mins(10),
                "it takes too long"
            );
        }
    }

    fn elapsed(&self) -> Duration {
        self.now - self.start
    }

    /// Connect, and return each end's ID.
    fn connected(&mut self) -> (Id, Id) {
        let ours = self.connect();
        let theirs = self.until(1, |id, event| {
            assert!(!matches!(event, Event::Closed(_)), "{event:?}");
            (*event == Event::Connected).then_some(id)
        });
        self.until(0, |_, event| {
            assert!(!matches!(event, Event::Closed(_)), "{event:?}");
            (*event == Event::Connected).then_some(())
        });
        (ours, theirs)
    }
}

fn byte(stream: u64, at: usize) -> u8 {
    u8::try_from((at.wrapping_mul(31) ^ (at >> 8) ^ usize::try_from(stream).unwrap()) & 0xff)
        .unwrap()
}

/// What an end does with a stream: write so much, and read to the end.
#[derive(Debug, Default)]
struct Work {
    to_write: usize,
    written: usize,
    is_finished: bool,
    read: usize,
    has_read_all: bool,
}

impl Work {
    fn go_on(&mut self, core: &mut dyn Core, id: Id, stream: u64) {
        while self.written < self.to_write {
            let end = self.to_write.min(self.written + 5000);
            let bytes: Vec<u8> = (self.written..end).map(|at| byte(stream, at)).collect();
            match core.write(id, stream, &bytes) {
                Ok(count) => self.written += count,
                Err(WriteError::Blocked) => break,
                Err(error) => panic!("{error} after {} bytes", self.written),
            }
        }
        if self.written == self.to_write && !self.is_finished {
            core.finish(id, stream).unwrap();
            self.is_finished = true;
        }
        let mut out = [0; 3000];
        while !self.has_read_all {
            match core.read(id, stream, &mut out) {
                Ok(0) => self.has_read_all = true,
                Ok(count) => {
                    for got in &out[..count] {
                        assert_eq!(*got, byte(stream, self.read), "at {}", self.read);
                        self.read += 1;
                    }
                }
                Err(ReadError::Blocked) => break,
                Err(error) => panic!("{error} after {} bytes", self.read),
            }
        }
    }
}

/// Exchange `streams` streams of `up` and `down` bytes, close, and return how long it took.
fn exchange(net: &mut Net, streams: usize, up: usize, down: usize) -> Duration {
    let (ours, theirs) = net.connected();
    assert_eq!(net.ends[0].protocol(ours), Some(b"test".to_vec()));
    assert_eq!(net.ends[1].protocol(theirs), Some(b"test".to_vec()));
    assert_eq!(net.ends[1].server_name(theirs), Some(NAME.to_owned()));
    assert_eq!(net.ends[0].certificates(ours).len(), 1);
    let ids = [ours, theirs];
    let mut work: [BTreeMap<u64, Work>; 2] = [BTreeMap::new(), BTreeMap::new()];
    let mut to_open = streams;
    loop {
        while to_open > 0
            && let Some(stream) = net.ends[0].open(ours, Direction::Both)
        {
            to_open -= 1;
            let to_write = up;
            work[0].insert(
                stream,
                Work {
                    to_write,
                    ..Work::default()
                },
            );
        }
        while let Some(stream) = net.ends[1].accept(theirs, Direction::Both) {
            let to_write = down;
            work[1].insert(
                stream,
                Work {
                    to_write,
                    ..Work::default()
                },
            );
        }
        let mut is_done = to_open == 0 && work[1].len() == streams;
        for end in 0..2 {
            for (stream, work) in &mut work[end] {
                if !work.is_finished || !work.has_read_all {
                    work.go_on(&mut *net.ends[end], ids[end], *stream);
                }
                is_done &= work.is_finished && work.has_read_all;
            }
        }
        if is_done {
            break;
        }
        assert!(net.step(), "nothing happens any more");
        assert!(net.elapsed() < Duration::from_mins(15), "it takes too long");
        for (_, event) in net.events.iter_mut().flat_map(std::mem::take) {
            assert!(!matches!(event, Event::Closed(_)), "{event:?}");
        }
    }
    assert!(work[1].values().all(|work| work.read == up));
    assert!(work[0].values().all(|work| work.read == down));
    let took = net.elapsed();
    net.ends[0].close(net.now, ours, 7, b"bye");
    let closed = |_, event: &Event| match event {
        Event::Closed(why) => Some(why.clone()),
        _ => None,
    };
    assert_eq!(net.until(0, closed), Closed::Here);
    if net.faults.lost == 0 {
        let reason = b"bye".to_vec();
        assert_eq!(net.until(1, closed), Closed::ByPeer { code: 7, reason });
    }
    while net.step() {}
    assert!(net.ends.iter().all(|end| end.is_empty()), "both forget it");
    took
}

fn pairs() -> impl Iterator<Item = (Backend, Backend)> {
    BACKENDS
        .iter()
        .flat_map(|one| BACKENDS.iter().map(|other| (*one, *other)))
}

#[test]
fn bytes_get_across_a_good_network() {
    for (one, other) in pairs() {
        let mut net = Net::new(&client(one), &server(other), Faults::default(), 1);
        let took = exchange(&mut net, 5, 3000, 300_000);
        println!(
            "{one:?} to {other:?}: {took:?}, {} datagrams",
            net.sizes.len()
        );
        assert!(
            took < Duration::from_secs(1),
            "{one:?} to {other:?}: {took:?}"
        );
        // The first datagram shows that the path carries enough.
        assert!(net.sizes[0].1 >= 1200);
    }
}

#[test]
fn bytes_get_across_a_bad_network() {
    let faults = Faults {
        lost: 5,
        doubled: 3,
        late: 10,
        damaged: 1,
    };
    for (one, other) in pairs() {
        for seed in 0..10 {
            let mut net = Net::new(&client(one), &server(other), faults, seed);
            let took = exchange(&mut net, 20, 20_000, 50_000);
            println!(
                "{one:?} to {other:?}, {seed}: {took:?}, {} datagrams",
                net.sizes.len()
            );
        }
    }
}

#[test]
fn bytes_get_across_a_terrible_network() {
    let faults = Faults {
        lost: 30,
        doubled: 10,
        late: 30,
        damaged: 5,
    };
    for (one, other) in pairs() {
        for seed in 0..10 {
            // (Nobody promises that a handshake gets through this in the usual time.)
            let transport = Config {
                handshake_timeout: Duration::from_mins(1),
                max_idle: Duration::from_mins(1),
                ..Config::default()
            };
            let (mut one_config, mut other_config) = (client(one), server(other));
            one_config.transport = transport.clone();
            other_config.transport = transport;
            let mut net = Net::new(&one_config, &other_config, faults, seed);
            let took = exchange(&mut net, 3, 2000, 20_000);
            println!("{one:?} to {other:?}, {seed}: {took:?}");
        }
    }
}

/// More than any window holds, with more streams than may be open at once.
#[test]
fn windows_and_stream_limits_move_on() {
    let transport = Config {
        receive_window: 50_000,
        stream_receive_window: 20_000,
        send_window: 40_000,
        max_streams_both: 4,
        ..Config::default()
    };
    for (one, other) in pairs() {
        let (mut one_config, mut other_config) = (client(one), server(other));
        one_config.transport = transport.clone();
        other_config.transport = transport.clone();
        let faults = Faults {
            lost: 1,
            ..Faults::default()
        };
        let mut net = Net::new(&one_config, &other_config, faults, 3);
        exchange(&mut net, 30, 70_000, 70_000);
    }
}

#[test]
fn larger_datagrams_are_found_to_arrive() {
    for (one, other) in pairs() {
        let (mut one_config, mut other_config) = (client(one), server(other));
        one_config.transport.max_datagram = 1452;
        other_config.transport.max_datagram = 1452;
        let mut net = Net::new(&one_config, &other_config, Faults::default(), 1);
        exchange(&mut net, 1, 10_000, 2_000_000);
        let largest = net
            .sizes
            .iter()
            .filter(|(end, _)| *end == 1)
            .map(|it| it.1)
            .max();
        assert!(
            largest.is_some_and(|largest| largest >= 1430),
            "{other:?}: {largest:?}"
        );
    }
}

/// A server with too much to do has clients come back with a token.
#[test]
fn clients_show_where_they_are() {
    for (one, other) in pairs() {
        let mut careful = server(other);
        careful.max_unvalidated = 0;
        let mut net = Net::new(&client(one), &careful, Faults::default(), 1);
        exchange(&mut net, 1, 100, 100);
        let first = net.sizes.iter().find(|(end, _)| *end == 1).unwrap().1;
        assert!(
            first < 200,
            "{other:?} answers {first} bytes instead of a Retry"
        );
        let faults = Faults {
            lost: 10,
            ..Faults::default()
        };
        for seed in 0..10 {
            exchange(
                &mut Net::new(&client(one), &careful, faults, seed),
                1,
                100,
                100,
            );
        }
    }
}

#[test]
fn resets_and_stops_get_across() {
    for (one, other) in pairs() {
        let faults = Faults {
            lost: 5,
            ..Faults::default()
        };
        let mut net = Net::new(&client(one), &server(other), faults, 4);
        let (ours, theirs) = net.connected();
        let stream = net.ends[0].open(ours, Direction::Both).unwrap();
        net.ends[0].write(ours, stream, b"hello").unwrap();
        let mut out = [0; 10];
        let accepted = loop {
            if let Some(stream) = net.ends[1].accept(theirs, Direction::Both) {
                break stream;
            }
            assert!(net.step());
        };
        assert_eq!(accepted, stream);
        while net.ends[1].read(theirs, stream, &mut out) != Ok(5) {
            assert!(net.step());
        }
        assert_eq!(
            net.ends[1].read(theirs, stream, &mut out),
            Err(ReadError::Blocked)
        );
        net.ends[0].reset(ours, stream, 70_000).unwrap();
        net.ends[0].stop(ours, stream, 9).unwrap();
        let (mut is_reset, mut is_stopped) = (false, false);
        while !(is_reset && is_stopped) {
            net.until(1, |_, event| match event {
                Event::Stream(StreamEvent::Readable(id)) => {
                    assert_eq!(*id, stream);
                    is_reset = true;
                    Some(())
                }
                Event::Stream(StreamEvent::Stopped(id, code)) => {
                    assert_eq!((*id, *code), (stream, 9));
                    is_stopped = true;
                    Some(())
                }
                _ => None,
            });
        }
        let read = net.ends[1].read(theirs, stream, &mut out);
        assert_eq!(read, Err(ReadError::Reset(70_000)));
        assert!(net.ends[1].write(theirs, stream, b"x").is_err());
        assert!(net.ends[0].write(ours, stream, b"x").is_err());
    }
}

fn why(_: Id, event: &Event) -> Option<Closed> {
    match event {
        Event::Closed(why) => Some(why.clone()),
        _ => None,
    }
}

#[test]
fn a_server_nobody_trusts_is_refused() {
    for (one, other) in pairs() {
        let mut config = client(one);
        let mut tls = (*tls().0).clone();
        let provider = rustls::crypto::ring::default_provider().into();
        tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth()
            .clone_with(tls.alpn_protocols);
        config.client = Some(Arc::new(tls));
        let mut net = Net::new(&config, &server(other), Faults::default(), 1);
        net.connect();
        let closed = net.until(0, why);
        assert!(matches!(closed, Closed::Failed { .. }), "{closed:?}");
        assert!(closed.to_string().contains("ertificate"), "{closed}");
    }
}

trait CloneWith {
    fn clone_with(self, protocols: Vec<Vec<u8>>) -> Self;
}

impl CloneWith for rustls::ClientConfig {
    fn clone_with(mut self, protocols: Vec<Vec<u8>>) -> Self {
        self.alpn_protocols = protocols;
        self
    }
}

#[test]
fn protocols_have_to_match() {
    for (one, other) in pairs() {
        let mut config = client(one);
        let mut tls = (*tls().0).clone();
        tls.alpn_protocols = vec![b"unheard-of".to_vec()];
        config.client = Some(Arc::new(tls));
        let mut net = Net::new(&config, &server(other), Faults::default(), 1);
        net.connect();
        // (120 is the alert `no_application_protocol`.)
        let closed = net.until(0, why);
        assert!(
            matches!(closed, Closed::Refused { code: 0x178, .. }),
            "{closed:?}"
        );
    }
}

#[test]
fn silence_ends_a_connection() {
    for (one, other) in pairs() {
        let mut config = client(one);
        config.transport.max_idle = Duration::from_secs(5);
        let mut net = Net::new(&config, &server(other), Faults::default(), 1);
        net.connected();
        let start = net.elapsed();
        assert_eq!(net.until(0, why), Closed::TimedOut);
        let took = net.elapsed().saturating_sub(start);
        assert!((4..=6).contains(&took.as_secs()), "{one:?}: {took:?}");

        config.transport.keep_alive = Some(Duration::from_secs(2));
        let mut net = Net::new(&config, &server(other), Faults::default(), 1);
        net.connected();
        while net.elapsed() < Duration::from_mins(1) {
            assert!(net.step());
        }
        assert!(
            net.events
                .iter()
                .flatten()
                .all(|(_, it)| !matches!(it, Event::Closed(_)))
        );
    }
}

/// A server that restarted tells clients that it knows them no more.
#[test]
fn a_forgotten_connection_is_reset() {
    for one in BACKENDS {
        let mut net = Net::new(&client(*one), &server(Backend::Ours), Faults::default(), 1);
        let (ours, theirs) = net.connected();
        while !net.flying.is_empty() {
            assert!(net.step());
        }
        // (Its words are lost.)
        net.faults.lost = 100;
        net.ends[1].close(net.now, theirs, 0, b"");
        while !net.ends[1].is_empty() {
            assert!(net.step());
        }
        net.faults.lost = 0;
        let stream = net.ends[0].open(ours, Direction::Both).unwrap();
        net.ends[0].write(ours, stream, b"are you there?").unwrap();
        assert_eq!(net.until(0, why), Closed::Reset, "{one:?}");
    }
}

/// Nothing a stranger sends brings anything down, or gets much of an answer.
#[test]
fn garbage_does_no_harm() {
    let mut random = Random(9);
    let mut net = Net::new(
        &client(Backend::Ours),
        &server(Backend::Ours),
        Faults::default(),
        1,
    );
    let (ours, theirs) = net.connected();
    let mut answered = 0;
    let mut sent = 0;
    for _ in 0..20_000 {
        let length = usize::try_from(random.next() % 1300).unwrap();
        let mut datagram: Vec<u8> = (0..length)
            .map(|_| u8::try_from(random.next() & 0xff).unwrap())
            .collect();
        if let [first, a, b, c, d, id, ..] = &mut datagram[..]
            && random.happens(70)
        {
            *first |= 0xc0;
            (*a, *b, *c, *d) = (0, 0, 0, 1);
            *id = 8;
        }
        sent += datagram.len();
        for end in 0..2 {
            let from = net.addresses[1 - end];
            net.ends[end].receive(net.now, from, &mut datagram.clone());
        }
        let mut out = Vec::new();
        while net.ends[1].transmit(net.now, &mut out).is_some() {
            answered += out.len();
        }
    }
    assert!(answered < sent, "{answered} bytes for {sent}");
    let stream = net.ends[0].open(ours, Direction::One).unwrap();
    net.ends[0].write(ours, stream, b"still here").unwrap();
    while net.ends[1].accept(theirs, Direction::One).is_none() {
        assert!(net.step());
    }
}
