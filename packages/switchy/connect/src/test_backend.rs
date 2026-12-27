//! An in-memory backend for tests: channels are pairs of fake sessions over
//! in-memory streams, whose route (kind, round-trip time, counters, a
//! throughput cap) and failures each test controls.

use std::collections::BTreeMap;
use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use switchy_async::io::{
    AsyncRead, AsyncWrite, DuplexStream, ReadBuf, ReadHalf, WriteHalf, duplex, split,
};
use switchy_async::sync::watch;
use switchy_async::time::{Sleep, sleep};
use switchy_p2p::{
    AddrHint, CloseReason, ConnectError, DatagramError, PeerAddr, PeerId, RecvStream, RouteInfo,
    RouteKind, RouteStats, SendStream, Stopped, StreamError, TransportLimits,
};

use crate::backend::{Backend, BoxRecvStream, BoxSendStream, Channel, Session};
use crate::link::queue::Queue;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How a fake route behaves.
#[derive(Clone, Debug)]
pub struct RouteSpec {
    pub kind: RouteKind,
    pub rtt: Duration,
    /// Bytes per second each side may write; unlimited for `None`.
    pub cap: Option<u64>,
    /// Whether it carries datagrams.
    pub datagrams: bool,
    /// Whether it reports [`RouteStats`] (else the link counts bytes itself).
    pub stats: bool,
    /// The stream credit each side's session reports
    /// ([`Session::incoming_stream_limit`]); not enforced.
    pub stream_limit: Option<usize>,
}

impl RouteSpec {
    pub const fn direct(rtt_ms: u64) -> Self {
        Self {
            kind: RouteKind::Direct,
            rtt: Duration::from_millis(rtt_ms),
            cap: None,
            datagrams: true,
            stats: true,
            stream_limit: None,
        }
    }

    pub fn relayed(rtt_ms: u64) -> Self {
        Self {
            kind: RouteKind::Relayed {
                relay: "https://relay.test".to_string(),
            },
            ..Self::direct(rtt_ms)
        }
    }
}

/// The shared state of one fake channel; side 0 dialed it.
pub struct FakeRoute {
    pub backend: String,
    spec: Mutex<RouteSpec>,
    closed: Mutex<[Option<CloseReason>; 2]>,
    closed_tx: watch::Sender<bool>,
    incoming: [Queue<(BoxSendStream, BoxRecvStream)>; 2],
    datagrams: [Queue<Vec<u8>>; 2],
    sent: [AtomicU64; 2],
    received: [AtomicU64; 2],
    opened: [AtomicU64; 2],
    datagrams_sent: [AtomicU64; 2],
}

impl FakeRoute {
    pub fn set_rtt(&self, rtt: Duration) {
        lock(&self.spec).rtt = rtt;
    }

    pub fn set_cap(&self, cap: Option<u64>) {
        lock(&self.spec).cap = cap;
    }

    /// Streams side `side` opened on it.
    pub fn opened(&self, side: usize) -> u64 {
        self.opened[side].load(Ordering::Acquire)
    }

    /// Datagrams side `side` sent on it.
    pub fn datagrams_sent(&self, side: usize) -> u64 {
        self.datagrams_sent[side].load(Ordering::Acquire)
    }

    pub fn is_closed(&self) -> bool {
        lock(&self.closed)[0].is_some()
    }

    /// Close it from side `side`, as `Session::close` does.
    fn close_from(&self, side: usize, code: u64, reason: &[u8]) {
        let remote = CloseReason::ApplicationClosed {
            code,
            reason: reason.to_vec(),
        };
        let mut reasons = [remote.clone(), remote];
        reasons[side] = CloseReason::LocallyClosed;
        self.end(reasons);
    }

    /// Fail it on both sides (the network path died).
    pub fn fail(&self) {
        self.end([CloseReason::TimedOut, CloseReason::TimedOut]);
    }

    fn end(&self, reasons: [CloseReason; 2]) {
        {
            let mut closed = lock(&self.closed);
            if closed[0].is_some() {
                return;
            }
            *closed = reasons.map(Some);
        }
        for queue in &self.incoming {
            queue.close();
        }
        for queue in &self.datagrams {
            queue.close();
        }
        self.closed_tx.send_replace(true);
    }

    fn reason(&self, side: usize) -> Option<CloseReason> {
        lock(&self.closed)[side].clone()
    }
}

struct FakeSession {
    route: Arc<FakeRoute>,
    side: usize,
    peer: PeerId,
    protocol: Vec<u8>,
}

/// What [`FakeSession::open_bi`] hands each side.
fn stream_pair(
    route: &Arc<FakeRoute>,
    side: usize,
) -> (
    (BoxSendStream, BoxRecvStream),
    (BoxSendStream, BoxRecvStream),
) {
    let (local, remote) = duplex(64 * 1024);
    let (local_read, local_write) = split(local);
    let (remote_read, remote_write) = split(remote);
    let local: (BoxSendStream, BoxRecvStream) = (
        Box::pin(FakeSend::new(local_write, route.clone(), side)),
        Box::pin(FakeRecv::new(local_read, route.clone(), side)),
    );
    let remote: (BoxSendStream, BoxRecvStream) = (
        Box::pin(FakeSend::new(remote_write, route.clone(), 1 - side)),
        Box::pin(FakeRecv::new(remote_read, route.clone(), 1 - side)),
    );
    (local, remote)
}

#[async_trait]
impl Session for FakeSession {
    fn peer(&self) -> PeerId {
        self.peer
    }

    fn protocol(&self) -> Vec<u8> {
        self.protocol.clone()
    }

    fn routes(&self) -> Vec<RouteInfo> {
        let spec = lock(&self.route.spec).clone();
        vec![RouteInfo {
            kind: spec.kind,
            remote: self.route.backend.clone(),
            rtt: Some(spec.rtt),
            selected: true,
            stats: spec.stats.then(|| RouteStats {
                bytes_sent: self.route.sent[self.side].load(Ordering::Acquire),
                bytes_received: self.route.received[self.side].load(Ordering::Acquire),
                ..RouteStats::default()
            }),
            details: switchy_p2p::Details::new(),
        }]
    }

    async fn open_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        if let Some(reason) = self.route.reason(self.side) {
            return Err(reason);
        }
        let (local, remote) = stream_pair(&self.route, self.side);
        self.route.opened[self.side].fetch_add(1, Ordering::AcqRel);
        self.route.incoming[1 - self.side].push(remote);
        Ok(local)
    }

    async fn accept_bi(&self) -> Result<(BoxSendStream, BoxRecvStream), CloseReason> {
        let stream = self.route.incoming[self.side].pop().await;
        stream.ok_or_else(|| {
            self.route
                .reason(self.side)
                .unwrap_or(CloseReason::LocallyClosed)
        })
    }

    fn max_datagram_size(&self) -> Option<usize> {
        lock(&self.route.spec).datagrams.then_some(1200)
    }

    fn incoming_stream_limit(&self) -> Option<usize> {
        lock(&self.route.spec).stream_limit
    }

    fn send_datagram(&self, data: Vec<u8>) -> Result<(), DatagramError> {
        if !lock(&self.route.spec).datagrams {
            return Err(DatagramError::Unsupported);
        }
        if let Some(reason) = self.route.reason(self.side) {
            return Err(DatagramError::Closed(reason));
        }
        self.route.datagrams_sent[self.side].fetch_add(1, Ordering::AcqRel);
        self.route.datagrams[1 - self.side].push(data);
        Ok(())
    }

    async fn read_datagram(&self) -> Result<Vec<u8>, DatagramError> {
        if !lock(&self.route.spec).datagrams {
            return Err(DatagramError::Unsupported);
        }
        let datagram = self.route.datagrams[self.side].pop().await;
        datagram.ok_or_else(|| {
            DatagramError::Closed(
                self.route
                    .reason(self.side)
                    .unwrap_or(CloseReason::LocallyClosed),
            )
        })
    }

    fn close(&self, code: u64, reason: &[u8]) {
        self.route.close_from(self.side, code, reason);
    }

    fn close_reason(&self) -> Option<CloseReason> {
        self.route.reason(self.side)
    }

    async fn closed(&self) -> CloseReason {
        let mut closed = self.route.closed_tx.subscribe();
        let _ = closed.wait_for(|closed| *closed).await;
        self.route
            .reason(self.side)
            .unwrap_or(CloseReason::LocallyClosed)
    }
}

/// A stream's sending half, paced to the route's cap.
struct FakeSend {
    inner: WriteHalf<DuplexStream>,
    route: Arc<FakeRoute>,
    side: usize,
    pause: Option<Pin<Box<Sleep>>>,
}

impl FakeSend {
    const fn new(inner: WriteHalf<DuplexStream>, route: Arc<FakeRoute>, side: usize) -> Self {
        Self {
            inner,
            route,
            side,
            pause: None,
        }
    }
}

impl AsyncWrite for FakeSend {
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if let Some(pause) = self.pause.as_mut() {
            if pause.as_mut().poll(cx).is_pending() {
                return Poll::Pending;
            }
            self.pause = None;
        }
        if let Some(reason) = self.route.reason(self.side) {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                reason.to_string(),
            )));
        }
        let cap = lock(&self.route.spec).cap;
        let chunk = cap.map_or(buf.len(), |cap| {
            buf.len()
                .min(usize::try_from((cap / 20).max(1)).unwrap_or(usize::MAX))
        });
        let poll = Pin::new(&mut self.inner).poll_write(cx, &buf[..chunk]);
        if let Poll::Ready(Ok(written)) = poll {
            let side = self.side;
            self.route.sent[side].fetch_add(written as u64, Ordering::AcqRel);
            self.route.received[1 - side].fetch_add(written as u64, Ordering::AcqRel);
            if let Some(cap) = cap {
                let pause = Duration::from_secs_f64(written as f64 / cap as f64);
                self.pause = Some(Box::pin(sleep(pause)));
            }
        }
        poll
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl SendStream for FakeSend {
    fn finish(&mut self) -> io::Result<()> {
        let mut cx = Context::from_waker(std::task::Waker::noop());
        match Pin::new(&mut self.inner).poll_shutdown(&mut cx) {
            Poll::Ready(result) => result,
            Poll::Pending => Ok(()),
        }
    }

    fn reset(&mut self, _code: u64) -> io::Result<()> {
        self.finish()
    }

    fn stopped(&self) -> Stopped {
        Box::pin(std::future::ready(Ok(None)))
    }
}

/// A stream's receiving half. Once the route closed, what was not read yet is
/// lost, as a QUIC close discards what was not delivered.
struct FakeRecv {
    inner: ReadHalf<DuplexStream>,
    route: Arc<FakeRoute>,
    side: usize,
    closed: Pin<Box<dyn Future<Output = ()> + Send>>,
}

impl FakeRecv {
    fn new(inner: ReadHalf<DuplexStream>, route: Arc<FakeRoute>, side: usize) -> Self {
        let mut closed = route.closed_tx.subscribe();
        Self {
            inner,
            route,
            side,
            closed: Box::pin(async move {
                let _ = closed.wait_for(|closed| *closed).await;
            }),
        }
    }
}

impl AsyncRead for FakeRecv {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if let Some(reason) = self.route.reason(self.side) {
            return Poll::Ready(Err(StreamError::ConnectionLost(reason).into()));
        }
        // Only to be woken by the close: it is over at most once.
        if self.closed.as_mut().poll(cx).is_ready() {
            let reason = self.route.reason(self.side);
            let reason = reason.unwrap_or(CloseReason::LocallyClosed);
            return Poll::Ready(Err(StreamError::ConnectionLost(reason).into()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl RecvStream for FakeRecv {
    fn stop(&mut self, _code: u64) -> io::Result<()> {
        Ok(())
    }
}

struct Listener {
    id: PeerId,
    queue: Queue<Channel>,
    protocols: Mutex<Vec<Vec<u8>>>,
}

/// The network fake backends reach each other on.
#[derive(Default)]
pub struct FakeNet {
    listeners: Mutex<BTreeMap<(String, String), Arc<Listener>>>,
}

impl FakeNet {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
}

/// One host's fake backend named `name`.
pub struct FakeBackend {
    name: String,
    host: String,
    net: Arc<FakeNet>,
    listener: Arc<Listener>,
    spec: Mutex<RouteSpec>,
    delay: Mutex<Duration>,
    fail_dials: AtomicBool,
    routes: Mutex<Vec<Arc<FakeRoute>>>,
    recorder: switchy_p2p::Recorder<switchy_p2p::EndpointEvent>,
}

impl FakeBackend {
    pub fn new(
        net: &Arc<FakeNet>,
        name: &str,
        host: &str,
        id: PeerId,
        spec: RouteSpec,
    ) -> Arc<Self> {
        let listener = Arc::new(Listener {
            id,
            queue: Queue::new(None),
            protocols: Mutex::new(Vec::new()),
        });
        lock(&net.listeners).insert((name.to_string(), host.to_string()), listener.clone());
        Arc::new(Self {
            name: name.to_string(),
            host: host.to_string(),
            net: net.clone(),
            listener,
            spec: Mutex::new(spec),
            delay: Mutex::new(Duration::ZERO),
            fail_dials: AtomicBool::new(false),
            routes: Mutex::new(Vec::new()),
            recorder: switchy_p2p::Recorder::default(),
        })
    }

    fn scheme(&self) -> String {
        format!("fake-{}", self.name)
    }

    /// How long its dials take.
    pub fn set_delay(&self, delay: Duration) {
        *lock(&self.delay) = delay;
    }

    /// Whether its dials fail.
    pub fn set_fail_dials(&self, fail: bool) {
        self.fail_dials.store(fail, Ordering::Release);
    }

    /// Record `event` as its endpoint's own.
    pub fn record(&self, event: switchy_p2p::EndpointEvent) {
        self.recorder.record(event);
    }

    /// The channels it dialed, oldest first.
    pub fn routes(&self) -> Vec<Arc<FakeRoute>> {
        lock(&self.routes).clone()
    }

    /// The channels it dialed that are still up.
    pub fn live_routes(&self) -> Vec<Arc<FakeRoute>> {
        self.routes()
            .into_iter()
            .filter(|route| !route.is_closed())
            .collect()
    }
}

#[async_trait]
impl Backend for FakeBackend {
    fn name(&self) -> &str {
        &self.name
    }

    fn can_reach(&self, addr: &PeerAddr) -> bool {
        let scheme = self.scheme();
        addr.hints
            .iter()
            .any(|hint| matches!(hint, AddrHint::Other { scheme: other, .. } if *other == scheme))
    }

    fn local_hints(&self) -> Vec<AddrHint> {
        vec![AddrHint::Other {
            scheme: self.scheme(),
            value: self.host.clone(),
        }]
    }

    async fn dial(
        &self,
        addr: &PeerAddr,
        protocol: &[u8],
        _limits: &TransportLimits,
        _context: &crate::DialContext,
    ) -> Result<Channel, ConnectError> {
        let delay = *lock(&self.delay);
        if !delay.is_zero() {
            sleep(delay).await;
        }
        if self.fail_dials.load(Ordering::Acquire) {
            return Err(ConnectError::dial(format!("{}: unreachable", self.name)));
        }
        let scheme = self.scheme();
        let host = addr.hints.iter().find_map(|hint| match hint {
            AddrHint::Other {
                scheme: other,
                value,
            } if *other == scheme => Some(value.clone()),
            _ => None,
        });
        let listener = host
            .and_then(|host| {
                lock(&self.net.listeners)
                    .get(&(self.name.clone(), host))
                    .cloned()
            })
            .ok_or_else(|| ConnectError::dial(format!("{}: no such host", self.name)))?;
        if !lock(&listener.protocols)
            .iter()
            .any(|accepted| accepted == protocol)
        {
            return Err(ConnectError::handshake(
                "no application protocol",
                Some(CloseReason::ConnectionClosed {
                    code: switchy_p2p::NO_APPLICATION_PROTOCOL,
                    reason: Vec::new(),
                }),
            ));
        }
        let route = Arc::new(FakeRoute {
            backend: self.name.clone(),
            spec: Mutex::new(lock(&self.spec).clone()),
            closed: Mutex::new([None, None]),
            closed_tx: watch::channel(false).0,
            incoming: [Queue::new(None), Queue::new(None)],
            datagrams: [Queue::new(None), Queue::new(None)],
            sent: [AtomicU64::new(0), AtomicU64::new(0)],
            received: [AtomicU64::new(0), AtomicU64::new(0)],
            opened: [AtomicU64::new(0), AtomicU64::new(0)],
            datagrams_sent: [AtomicU64::new(0), AtomicU64::new(0)],
        });
        lock(&self.routes).push(route.clone());
        listener.queue.push(Channel::Session(Box::new(FakeSession {
            route: route.clone(),
            side: 1,
            peer: self.listener.id,
            protocol: protocol.to_vec(),
        })));
        Ok(Channel::Session(Box::new(FakeSession {
            route,
            side: 0,
            // Whoever is at the address: comparing it with who was meant is
            // the connector's to do.
            peer: listener.id,
            protocol: protocol.to_vec(),
        })))
    }

    async fn accept(&self) -> Option<Channel> {
        self.listener.queue.pop().await
    }

    fn observer(&self) -> Option<switchy_p2p::Observer<switchy_p2p::EndpointEvent>> {
        Some(self.recorder.observer())
    }

    fn set_protocols(&self, protocols: &[Vec<u8>]) -> io::Result<()> {
        *lock(&self.listener.protocols) = protocols.to_vec();
        Ok(())
    }

    async fn close(&self) {
        self.listener.queue.close();
        lock(&self.net.listeners).remove(&(self.name.clone(), self.host.clone()));
    }
}

/// Moves the simulator's clock while it lives: one millisecond per turn of
/// the executor (the simulator's clock otherwise moves only inside a
/// simulation run).
pub struct Clock(switchy_async::task::JoinHandle<()>);

impl Clock {
    pub fn drive() -> Self {
        switchy_time::simulator::set_step_multiplier(1);
        Self(switchy_async::task::spawn(async {
            loop {
                switchy_async::task::yield_now().await;
                let _ = switchy_time::simulator::next_step();
            }
        }))
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        self.0.abort();
    }
}
