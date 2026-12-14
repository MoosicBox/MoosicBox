//! Resumable streams over an in-memory link whose carriers a test can cut,
//! on the simulator's clock.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use pretty_assertions::assert_eq;
use switchy_async::io::{
    AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, DuplexStream, ReadBuf, ReadHalf,
    WriteHalf, duplex, split,
};
use switchy_async::sync::{mpsc, watch};
use switchy_async::task::spawn;
use switchy_async::time::{sleep, timeout};

use super::stream::{Event, Stream, reopen};
use super::wire::{FRAME_ACK, FRAME_DATA, Frame, Header, MAX_FRAME, OP_RESUME};
use super::*;
use crate::link::stream::HeldBack;
use crate::test_backend::Clock;

/// How long a test waits for something that should happen.
const GUARD: Duration = Duration::from_secs(60);

const SESSION: KindId = 0;
const FORWARD: KindId = 1;
const SESSION_WINDOW: usize = 2 * 1024 * 1024;
const FORWARD_WINDOW: usize = 1024 * 1024;

/// Two kinds, as an application with interactive sessions and forwarded
/// connections would configure them.
fn config(sessions: Option<usize>, forwards: Option<usize>) -> ResumeConfig {
    ResumeConfig::default().with_kinds(vec![
        StreamKind::new(SESSION, "session")
            .with_window(SESSION_WINDOW)
            .with_accept(sessions),
        StreamKind::new(FORWARD, "forward")
            .with_window(FORWARD_WINDOW)
            .with_accept(forwards),
    ])
}

async fn until(what: &str, mut ready: impl FnMut() -> bool) {
    timeout(GUARD, async {
        while !ready() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

/// Cuts every carrier of one route at once.
#[derive(Clone, Default)]
struct Cut(Arc<Mutex<(bool, Vec<Waker>)>>);

impl Cut {
    fn cut(&self) {
        let mut state = self.0.lock().unwrap();
        state.0 = true;
        for waker in state.1.drain(..) {
            waker.wake();
        }
    }

    fn check(&self, cx: &Context<'_>) -> bool {
        let mut state = self.0.lock().unwrap();
        if !state.0 {
            state.1.push(cx.waker().clone());
        }
        state.0
    }
}

fn cut_error() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "route cut")
}

/// One half of a carrier that fails once its route is cut.
struct Cuttable<T> {
    inner: T,
    cut: Cut,
}

impl<T: AsyncRead + Unpin> AsyncRead for Cuttable<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.cut.check(cx) {
            return Poll::Ready(Err(cut_error()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Cuttable<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.cut.check(cx) {
            return Poll::Ready(Err(cut_error()));
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.cut.check(cx) {
            return Poll::Ready(Err(cut_error()));
        }
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

/// A link: carriers open on the current route and reach the acceptor.
struct FakeLink {
    route: AtomicU32,
    cuts: Mutex<HashMap<u32, Cut>>,
    accepted: mpsc::UnboundedSender<Carrier>,
    changes: watch::Sender<u64>,
    opened: AtomicU32,
    held_back: Arc<HeldBack>,
}

impl FakeLink {
    fn new() -> (Arc<Self>, mpsc::UnboundedReceiver<Carrier>) {
        let (accepted, carriers) = mpsc::unbounded_channel();
        let (changes, _) = watch::channel(0);
        (
            Arc::new(Self {
                route: AtomicU32::new(1),
                cuts: Mutex::new(HashMap::new()),
                accepted,
                changes,
                opened: AtomicU32::new(0),
                held_back: Arc::default(),
            }),
            carriers,
        )
    }

    fn cut_of(&self, route: u32) -> Cut {
        self.cuts.lock().unwrap().entry(route).or_default().clone()
    }

    /// Cut every carrier on `route`, and move new ones to `next`.
    fn fail_route(&self, route: u32, next: u32) {
        self.route.store(next, Ordering::SeqCst);
        self.cut_of(route).cut();
        self.changes.send_modify(|count| *count += 1);
    }

    /// Move new carriers to `next` without cutting the old route.
    fn switch(&self, next: u32) {
        self.route.store(next, Ordering::SeqCst);
        self.changes.send_modify(|count| *count += 1);
    }
}

struct LinkOpener(Arc<FakeLink>);

impl Opener for LinkOpener {
    fn open(&self) -> OpenFuture {
        let link = Arc::clone(&self.0);
        Box::pin(async move {
            let route = link.route.load(Ordering::SeqCst);
            let cut = link.cut_of(route);
            let (near, far) = duplex(16 * 1024);
            let (near_read, near_write) = split(near);
            let (far_read, far_write) = split(far);
            let wrap_read = |inner| -> CarrierRecv {
                Box::pin(Cuttable {
                    inner,
                    cut: cut.clone(),
                })
            };
            let wrap_write = |inner| -> CarrierSend {
                Box::pin(Cuttable {
                    inner,
                    cut: cut.clone(),
                })
            };
            link.opened.fetch_add(1, Ordering::SeqCst);
            link.accepted
                .send(Carrier {
                    route,
                    send: wrap_write(far_write),
                    recv: wrap_read(far_read),
                })
                .map_err(|_| io::Error::other("the acceptor is gone"))?;
            Ok(Carrier {
                route,
                send: wrap_write(near_write),
                recv: wrap_read(near_read),
            })
        })
    }

    fn current_route(&self) -> Option<u32> {
        Some(self.0.route.load(Ordering::SeqCst))
    }

    fn hold_back(&self) -> Option<HoldBack> {
        Some(HoldBack::new(Arc::clone(&self.0.held_back)))
    }
}

/// The accepting side: every new stream goes to `streams`, with its kind.
fn serve_kinds(
    acceptor: Acceptor,
    mut carriers: mpsc::UnboundedReceiver<Carrier>,
) -> mpsc::UnboundedReceiver<(KindId, DuplexStream)> {
    let (streams_tx, streams) = mpsc::unbounded_channel();
    drop(spawn(async move {
        while let Some(carrier) = carriers.recv().await {
            let acceptor = acceptor.clone();
            let streams_tx = streams_tx.clone();
            drop(spawn(async move {
                if let Ok(Some(accepted)) = acceptor.accept(carrier).await {
                    let _ = streams_tx.send(accepted);
                }
            }));
        }
    }));
    streams
}

/// [`serve_kinds`] for session streams alone.
fn serve(
    acceptor: Acceptor,
    carriers: mpsc::UnboundedReceiver<Carrier>,
) -> mpsc::UnboundedReceiver<DuplexStream> {
    let mut accepted = serve_kinds(acceptor, carriers);
    let (streams_tx, streams) = mpsc::unbounded_channel();
    drop(spawn(async move {
        while let Some((kind, stream)) = accepted.recv().await {
            assert_eq!(kind, SESSION);
            let _ = streams_tx.send(stream);
        }
    }));
    streams
}

fn ledger(config: &ResumeConfig) -> Arc<Ledger> {
    Arc::new(Ledger::new(config))
}

/// A session stream over `opener`, counted in a ledger of its own.
async fn open_session(
    opener: Arc<dyn Opener>,
    changes: watch::Receiver<u64>,
    config: &Arc<ResumeConfig>,
) -> io::Result<DuplexStream> {
    open(opener, changes, Arc::clone(config), SESSION, ledger(config)).await
}

struct Pair {
    link: Arc<FakeLink>,
    acceptor: Acceptor,
    client: DuplexStream,
    host: DuplexStream,
}

async fn pair(config: ResumeConfig) -> Pair {
    let config = Arc::new(config);
    let (link, carriers) = FakeLink::new();
    let acceptor = Acceptor::new(
        link.changes.subscribe(),
        Arc::clone(&config),
        ledger(&config),
    );
    let mut streams = serve(acceptor.clone(), carriers);
    let client = open_session(
        Arc::new(LinkOpener(Arc::clone(&link))),
        link.changes.subscribe(),
        &config,
    )
    .await
    .unwrap();
    let host = timeout(GUARD, streams.recv()).await.unwrap().unwrap();
    Pair {
        link,
        acceptor,
        client,
        host,
    }
}

/// Whether two byte strings are equal (without printing megabytes when
/// they differ).
fn same(a: &[u8], b: &[u8]) -> bool {
    a == b
}

pub fn pattern(length: usize, seed: u8) -> Vec<u8> {
    (0..length)
        .map(|index| {
            let byte = u8::try_from(index % 251).unwrap();
            byte.wrapping_mul(31).wrapping_add(seed)
        })
        .collect()
}

/// Write all of `bytes` and finish, while the other direction is read.
async fn write_then_finish(mut stream: WriteHalf<DuplexStream>, bytes: Vec<u8>) {
    stream.write_all(&bytes).await.unwrap();
    stream.shutdown().await.unwrap();
}

async fn read_all(mut stream: ReadHalf<DuplexStream>) -> Vec<u8> {
    let mut out = Vec::new();
    stream.read_to_end(&mut out).await.unwrap();
    out
}

#[test_log::test(switchy_async::test)]
async fn bytes_cross_both_ways_and_both_ends_finish() {
    let _clock = Clock::drive();
    let Pair {
        client,
        host,
        acceptor,
        ..
    } = pair(config(Some(8), None)).await;
    let (client_read, client_write) = split(client);
    let (host_read, host_write) = split(host);
    let up = pattern(300_000, 1);
    let down = pattern(500_000, 2);
    let tasks = async {
        switchy_async::join!(
            write_then_finish(client_write, up.clone()),
            write_then_finish(host_write, down.clone()),
            read_all(host_read),
            read_all(client_read),
        )
    };
    let ((), (), at_host, at_client) = timeout(GUARD, tasks).await.unwrap();
    assert!(same(&at_host, &up));
    assert!(same(&at_client, &down));
    // Both sides done: the acceptor forgets the stream.
    until("the acceptor to forget the stream", || acceptor.is_empty()).await;
}

/// Cut the route under a stream while both directions carry more than a
/// window: every byte arrives once, in order, over the next route.
#[test_log::test(switchy_async::test)]
async fn a_cut_route_resumes_on_the_next_without_a_gap_or_a_repeat() {
    let _clock = Clock::drive();
    let Pair {
        link, client, host, ..
    } = pair(config(Some(8), None)).await;
    let (client_read, client_write) = split(client);
    let (host_read, host_write) = split(host);
    let up = pattern(3 * SESSION_WINDOW, 3);
    let down = pattern(3 * SESSION_WINDOW + 17, 4);
    // The host's reader cuts the route under the stream twice, mid-transfer.
    let cutting_reader = {
        let link = Arc::clone(&link);
        async move {
            let mut host_read = host_read;
            let mut out = Vec::new();
            let mut buffer = vec![0; 32 * 1024];
            let mut cuts = [(SESSION_WINDOW / 2, 1, 2), (2 * SESSION_WINDOW, 2, 3)]
                .into_iter()
                .peekable();
            loop {
                let count = host_read.read(&mut buffer).await.unwrap();
                if count == 0 {
                    return out;
                }
                out.extend_from_slice(&buffer[..count]);
                if let Some(&(at, route, next)) = cuts.peek()
                    && out.len() >= at
                {
                    link.fail_route(route, next);
                    cuts.next();
                }
            }
        }
    };
    let tasks = async {
        switchy_async::join!(
            write_then_finish(client_write, up.clone()),
            write_then_finish(host_write, down.clone()),
            cutting_reader,
            read_all(client_read),
        )
    };
    let ((), (), at_host, at_client) = timeout(GUARD, tasks).await.unwrap();
    assert_eq!(at_host.len(), up.len());
    assert!(
        at_host == up,
        "the host read other bytes than the client wrote"
    );
    assert!(
        at_client == down,
        "the client read other bytes than the host wrote"
    );
    assert!(
        link.opened.load(Ordering::SeqCst) >= 3,
        "the stream never resumed"
    );
}

/// A switch moves the stream to the new route before the old one goes:
/// cutting the old route afterwards loses nothing.
#[test_log::test(switchy_async::test)]
async fn a_switch_moves_the_stream_before_the_old_route_goes() {
    let _clock = Clock::drive();
    let Pair {
        link, client, host, ..
    } = pair(config(Some(8), None)).await;
    let (mut client_read, mut client_write) = split(client);
    let (mut host_read, mut host_write) = split(host);
    client_write.write_all(b"before").await.unwrap();
    let mut buffer = [0; 6];
    host_read.read_exact(&mut buffer).await.unwrap();
    assert_eq!(&buffer, b"before");
    link.switch(2);
    until("the stream to move", || {
        link.opened.load(Ordering::SeqCst) == 2
    })
    .await;
    // Moved: the old route can go.
    link.cut_of(1).cut();
    host_write.write_all(b"after").await.unwrap();
    let mut buffer = [0; 5];
    timeout(GUARD, client_read.read_exact(&mut buffer))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&buffer, b"after");
    assert_eq!(
        link.opened.load(Ordering::SeqCst),
        2,
        "the cut of a route the stream had left made it resume again"
    );
}

/// With no carrier back within the window, both ends fail instead of hanging.
#[test_log::test(switchy_async::test)]
async fn a_stream_without_a_carrier_past_its_window_fails() {
    let _clock = Clock::drive();
    let Pair {
        link, client, host, ..
    } = pair(config(Some(8), None).with_resume_window(Duration::from_millis(300))).await;
    // Every route cut, and new carriers cut as they open.
    for route in 1..=3 {
        link.cut_of(route).cut();
    }
    link.fail_route(1, 2);
    let (mut client_read, _client_write) = split(client);
    let (mut host_read, _host_write) = split(host);
    let mut buffer = [0; 1];
    let at_client = timeout(GUARD, client_read.read(&mut buffer)).await.unwrap();
    assert!(matches!(at_client, Ok(0) | Err(_)), "{at_client:?}");
    let at_host = timeout(GUARD, host_read.read(&mut buffer)).await.unwrap();
    assert!(matches!(at_host, Ok(0) | Err(_)), "{at_host:?}");
}

/// A link whose carriers never open (a route out of stream credit waits
/// rather than failing).
struct StalledOpener;

impl Opener for StalledOpener {
    fn open(&self) -> OpenFuture {
        Box::pin(std::future::pending())
    }

    fn current_route(&self) -> Option<u32> {
        Some(1)
    }
}

/// Opening a stream whose carrier never comes fails within the window
/// instead of hanging.
#[test_log::test(switchy_async::test)]
async fn a_stream_whose_carrier_never_opens_fails_within_its_window() {
    let _clock = Clock::drive();
    let (_changes_tx, changes) = watch::channel(0);
    let config = Arc::new(config(Some(8), None).with_resume_window(Duration::from_millis(200)));
    let opened = timeout(
        GUARD,
        open(
            Arc::new(StalledOpener),
            changes,
            Arc::clone(&config),
            SESSION,
            ledger(&config),
        ),
    )
    .await
    .expect("the open is bounded by the window");
    assert_eq!(opened.unwrap_err().kind(), io::ErrorKind::TimedOut);
}

/// Past its stream limit an acceptor refuses new streams, and a resume of a
/// stream it does not have is refused as unknown.
#[test_log::test(switchy_async::test)]
async fn an_acceptor_refuses_streams_past_its_limit_and_unknown_resumes() {
    let _clock = Clock::drive();
    let config = Arc::new(config(Some(1), None));
    let (link, carriers) = FakeLink::new();
    let acceptor = Acceptor::new(
        link.changes.subscribe(),
        Arc::clone(&config),
        ledger(&config),
    );
    let mut streams = serve(acceptor.clone(), carriers);
    let opener: Arc<dyn Opener> = Arc::new(LinkOpener(Arc::clone(&link)));
    let first = open_session(Arc::clone(&opener), link.changes.subscribe(), &config)
        .await
        .unwrap();
    let _first_host = streams.recv().await.unwrap();
    let refused = open_session(Arc::clone(&opener), link.changes.subscribe(), &config)
        .await
        .unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::ConnectionRefused);
    let unknown = reopen(
        opener,
        Header {
            op: OP_RESUME,
            id: [7; 16],
            received: 0,
            kind: 0,
        },
        &config,
    )
    .await
    .unwrap_err();
    assert_eq!(unknown.kind(), io::ErrorKind::NotFound);
    drop(first);
}

#[test_log::test(switchy_async::test)]
async fn frames_round_trip_and_malformed_ones_are_refused() {
    let frames = [
        Frame::Data {
            offset: 9,
            bytes: b"hello".to_vec(),
        },
        Frame::Ack {
            delivered: 42,
            end: true,
        },
        Frame::End { offset: 7 },
        Frame::Reset,
    ];
    for frame in frames {
        let mut recv: CarrierRecv = Box::pin(std::io::Cursor::new(frame.encode()));
        assert_eq!(Frame::read(&mut recv).await.unwrap(), Some(frame));
        assert_eq!(Frame::read(&mut recv).await.unwrap(), None);
    }
    for bad in [
        vec![9],
        vec![FRAME_ACK, 0, 0, 0, 0, 0, 0, 0, 0, 2],
        // A data frame larger than the limit.
        [
            vec![FRAME_DATA],
            vec![0; 8],
            1_000_000_u32.to_be_bytes().to_vec(),
        ]
        .concat(),
    ] {
        let mut recv: CarrierRecv = Box::pin(std::io::Cursor::new(bad));
        assert!(Frame::read(&mut recv).await.is_err());
    }
}

#[test_log::test(switchy_async::test)]
async fn a_stream_refuses_data_past_what_it_received_and_acks_of_unsent_bytes() {
    let (events, _) = mpsc::unbounded_channel::<Event>();
    let config = config(Some(8), None);
    let mut stream = Stream::new(
        [0; 16],
        (0, SESSION_WINDOW),
        config.resume_window,
        ledger(&config),
        None,
        events,
    );
    assert!(
        stream
            .frame(Frame::Data {
                offset: 5,
                bytes: vec![1],
            })
            .is_err()
    );
    assert!(
        stream
            .frame(Frame::Ack {
                delivered: 1,
                end: false,
            })
            .is_err()
    );
    // A repeat is dropped by offset.
    for _ in 0..2 {
        stream
            .frame(Frame::Data {
                offset: 0,
                bytes: b"abc".to_vec(),
            })
            .unwrap();
    }
    stream
        .frame(Frame::Data {
            offset: 1,
            bytes: b"bcd".to_vec(),
        })
        .unwrap();
    assert_eq!(stream.pending.iter().copied().collect::<Vec<_>>(), b"abcd");
    assert!(
        stream.frame(Frame::End { offset: 2 }).is_err(),
        "an end before received data"
    );
}

/// An acceptor that takes forwards next to sessions, each kind up to its own
/// limit: it says which kinds it takes, hands each stream over with its
/// kind, refuses a kind it does not take, and counts each kind's streams and
/// bytes in its ledger.
#[test_log::test(switchy_async::test)]
async fn streams_carry_their_kind_within_each_kinds_limit() {
    let _clock = Clock::drive();
    let config = Arc::new(config(Some(2), Some(1)));
    let (link, carriers) = FakeLink::new();
    let host_ledger = ledger(&config);
    let acceptor = Acceptor::new(
        link.changes.subscribe(),
        Arc::clone(&config),
        Arc::clone(&host_ledger),
    );
    let mut streams = serve_kinds(acceptor.clone(), carriers);
    let opener: Arc<dyn Opener> = Arc::new(LinkOpener(Arc::clone(&link)));
    assert_eq!(
        accepted_kinds(opener.as_ref(), &config).await.unwrap(),
        Accepts::Kinds(vec![SESSION, FORWARD])
    );
    let client_ledger = ledger(&config);
    let open_kind = |kind| {
        open(
            Arc::clone(&opener),
            link.changes.subscribe(),
            Arc::clone(&config),
            kind,
            Arc::clone(&client_ledger),
        )
    };
    let mut forward = open_kind(FORWARD).await.unwrap();
    let (kind, mut at_host) = timeout(GUARD, streams.recv()).await.unwrap().unwrap();
    assert_eq!(kind, FORWARD);
    // The forward limit is the forward kind's alone.
    let busy = open_kind(FORWARD).await.unwrap_err();
    assert_eq!(busy.kind(), io::ErrorKind::ConnectionRefused);
    let _session = open_kind(SESSION).await.unwrap();
    let (kind, _session_at_host) = streams.recv().await.unwrap();
    assert_eq!(kind, SESSION);

    forward.write_all(b"ping").await.unwrap();
    let mut buffer = [0; 4];
    at_host.read_exact(&mut buffer).await.unwrap();
    assert_eq!(&buffer, b"ping");
    at_host.write_all(b"pong!").await.unwrap();
    let mut buffer = [0; 5];
    forward.read_exact(&mut buffer).await.unwrap();
    let report = client_ledger.report();
    let forwards = &report.kinds[1];
    assert_eq!((forwards.id, forwards.kind.as_str()), (FORWARD, "forward"));
    assert_eq!((forwards.open, forwards.opened), (1, 1));
    assert_eq!((forwards.bytes_sent, forwards.bytes_received), (4, 5));
    assert_eq!((report.kinds[0].open, report.kinds[0].opened), (1, 1));
    let host_forwards = &host_ledger.report().kinds[1];
    assert_eq!(
        (host_forwards.bytes_sent, host_forwards.bytes_received),
        (5, 4)
    );
    // Everything was acknowledged: nothing is held.
    until("the forward's bytes to be acknowledged", || {
        client_ledger.report().kinds[1].buffered == 0 && host_ledger.buffered() == 0
    })
    .await;

    // Ended on both sides: the forward's slot is free again.
    drop(forward);
    drop(at_host);
    until("the forward to end", || {
        client_ledger.report().kinds[1].open == 0 && host_ledger.report().kinds[1].open == 0
    })
    .await;
    let _again = open_kind(FORWARD).await.unwrap();

    // An acceptor that takes sessions only refuses a forward, and says so.
    let (link, carriers) = FakeLink::new();
    let sessions_only = Acceptor::new(
        link.changes.subscribe(),
        Arc::clone(&config),
        ledger(&config),
    );
    sessions_only.set_limit(FORWARD, None);
    let _streams = serve_kinds(sessions_only, carriers);
    let opener: Arc<dyn Opener> = Arc::new(LinkOpener(Arc::clone(&link)));
    assert_eq!(
        accepted_kinds(opener.as_ref(), &config).await.unwrap(),
        Accepts::Kinds(vec![SESSION])
    );
    let refused = open(
        opener,
        link.changes.subscribe(),
        Arc::clone(&config),
        FORWARD,
        ledger(&config),
    )
    .await
    .unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::Unsupported);
}

/// A kind this side does not configure cannot be opened, and an acceptor
/// refuses a kind it does not configure as unsupported (and leaves kinds
/// the asking side does not know out of its answer).
#[test_log::test(switchy_async::test)]
async fn unknown_kinds_are_refused_on_both_sides() {
    let _clock = Clock::drive();
    let wider = Arc::new(config(Some(2), Some(2)).with_kind(StreamKind::new(9, "extra")));
    let narrower = Arc::new(config(Some(2), Some(2)));
    let (link, carriers) = FakeLink::new();
    let acceptor = Acceptor::new(
        link.changes.subscribe(),
        Arc::clone(&narrower),
        ledger(&narrower),
    );
    let _streams = serve_kinds(acceptor, carriers);
    let opener: Arc<dyn Opener> = Arc::new(LinkOpener(Arc::clone(&link)));
    let unconfigured = open(
        Arc::clone(&opener),
        link.changes.subscribe(),
        Arc::clone(&narrower),
        9,
        ledger(&narrower),
    )
    .await
    .unwrap_err();
    assert_eq!(unconfigured.kind(), io::ErrorKind::InvalidInput);
    let refused = open(
        Arc::clone(&opener),
        link.changes.subscribe(),
        Arc::clone(&wider),
        9,
        ledger(&wider),
    )
    .await
    .unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::Unsupported);

    // An acceptor that takes a kind the asking side does not know: left out.
    let (link, carriers) = FakeLink::new();
    let acceptor = Acceptor::new(link.changes.subscribe(), Arc::clone(&wider), ledger(&wider));
    let _streams = serve_kinds(acceptor, carriers);
    let opener = LinkOpener(Arc::clone(&link));
    assert_eq!(
        accepted_kinds(&opener, &narrower).await.unwrap(),
        Accepts::Kinds(vec![SESSION, FORWARD])
    );
    assert_eq!(
        accepted_kinds(&opener, &wider).await.unwrap(),
        Accepts::Kinds(vec![SESSION, FORWARD, 9])
    );
}

/// An acceptor from before kinds reads a header's fixed part, knows neither
/// a new stream of a kind nor the question, and closes the carrier without
/// an answer: the opener reads that as [`Accepts::Unanswered`], on the
/// carrier's route.
#[test_log::test(switchy_async::test)]
async fn an_acceptor_from_before_kinds_leaves_the_question_unanswered() {
    let _clock = Clock::drive();
    let (link, mut carriers) = FakeLink::new();
    drop(spawn(async move {
        while let Some(mut carrier) = carriers.recv().await {
            let mut header = [0; 29];
            if carrier.recv.read_exact(&mut header).await.is_ok() {
                // What an old acceptor does with an operation it does not know.
                assert!(header[4] > OP_RESUME, "{header:?}");
            }
            drop(carrier);
        }
    }));
    let opener = LinkOpener(Arc::clone(&link));
    assert_eq!(
        accepted_kinds(&opener, &config(Some(8), None))
            .await
            .unwrap(),
        Accepts::Unanswered { route: 1 }
    );
}

/// The budget [`streams_share_the_links_budget_and_all_finish`] shares.
const BUDGET: usize = 256 * 1024;
/// The streams that share it.
const STREAMS: u8 = 4;

/// Streams that together write far more than the link's budget all finish
/// with their bytes intact: past the budget each sends a frame at a time,
/// and what the ledger holds never strays much past it and drains to
/// nothing.
#[test_log::test(switchy_async::test)]
async fn streams_share_the_links_budget_and_all_finish() {
    let _clock = Clock::drive();
    let config = Arc::new(config(None, Some(usize::from(STREAMS))).with_link_budget(BUDGET));
    let (link, carriers) = FakeLink::new();
    let acceptor = Acceptor::new(
        link.changes.subscribe(),
        Arc::clone(&config),
        ledger(&config),
    );
    let mut streams = serve_kinds(acceptor, carriers);
    let client_ledger = ledger(&config);
    let opener: Arc<dyn Opener> = Arc::new(LinkOpener(Arc::clone(&link)));
    let mut transfers = Vec::new();
    for seed in 0..STREAMS {
        let client = open(
            Arc::clone(&opener),
            link.changes.subscribe(),
            Arc::clone(&config),
            FORWARD,
            Arc::clone(&client_ledger),
        )
        .await
        .unwrap();
        let (_, host) = streams.recv().await.unwrap();
        let bytes = pattern(3 * BUDGET, seed);
        let (_client_read, client_write) = split(client);
        let (host_read, _host_write) = split(host);
        let ledger = Arc::clone(&client_ledger);
        transfers.push(spawn(async move {
            // The host reads slowly, so the client's bytes pile up unacknowledged.
            let reader = async move {
                let mut host_read = host_read;
                let mut out = Vec::new();
                let mut buffer = vec![0; 16 * 1024];
                loop {
                    let count = host_read.read(&mut buffer).await.unwrap();
                    if count == 0 {
                        return out;
                    }
                    out.extend_from_slice(&buffer[..count]);
                    assert!(
                        ledger.buffered() <= BUDGET + usize::from(STREAMS) * 2 * MAX_FRAME,
                        "the link holds {} bytes",
                        ledger.buffered()
                    );
                    sleep(Duration::from_millis(1)).await;
                }
            };
            let (read, ()) =
                switchy_async::join!(reader, write_then_finish(client_write, bytes.clone()));
            assert!(same(&read, &bytes), "stream {seed} read other bytes");
        }));
    }
    timeout(GUARD, async {
        for transfer in transfers {
            transfer.await.unwrap();
        }
    })
    .await
    .unwrap();
    until("the link's budget to drain", || {
        client_ledger.buffered() == 0
    })
    .await;
    assert_eq!(
        client_ledger.report().kinds[1].bytes_sent,
        3 * u64::try_from(BUDGET).unwrap() * u64::from(STREAMS)
    );
}

/// A stream whose window is full while its application has more to send
/// reports holding data back (to the link and in the ledger), and stops as
/// soon as the peer reads.
#[test_log::test(switchy_async::test)]
async fn a_full_window_holds_back_until_the_peer_reads() {
    let _clock = Clock::drive();
    let config = Arc::new(
        config(Some(2), None)
            .with_kind(StreamKind::new(SESSION, "session").with_window(128 * 1024)),
    );
    let (link, carriers) = FakeLink::new();
    let acceptor = Acceptor::new(
        link.changes.subscribe(),
        Arc::clone(&config),
        ledger(&config),
    );
    let mut streams = serve(acceptor, carriers);
    let client_ledger = ledger(&config);
    let client = open(
        Arc::new(LinkOpener(Arc::clone(&link))),
        link.changes.subscribe(),
        Arc::clone(&config),
        SESSION,
        Arc::clone(&client_ledger),
    )
    .await
    .unwrap();
    let mut host = streams.recv().await.unwrap();
    let (_client_read, client_write) = split(client);
    let bytes = pattern(1024 * 1024, 5);
    let writer = spawn(write_then_finish(client_write, bytes.clone()));
    // Nobody reads at the host (past what its in-memory buffer takes): the
    // window fills and the rest waits, reported to the link and counted in
    // the ledger with a window's bytes held.
    until("the stream to hold data back", || {
        let kind = &client_ledger.report().kinds[0];
        link.held_back.read().0 == 1 && kind.held_back == 1 && kind.buffered >= 128 * 1024
    })
    .await;
    let mut read = Vec::new();
    timeout(GUARD, host.read_to_end(&mut read))
        .await
        .unwrap()
        .unwrap();
    assert!(same(&read, &bytes));
    writer.await.unwrap();
    until("the stream to stop holding back", || {
        link.held_back.read().0 == 0 && client_ledger.report().kinds[0].held_back == 0
    })
    .await;
}

/// With a stream credit, the acceptor keeps every stream of the link within
/// it (less the reserved streams): past it, a stream within its kind's
/// limit is refused as busy.
#[test_log::test(switchy_async::test)]
async fn an_acceptor_keeps_streams_within_the_routes_credit() {
    let _clock = Clock::drive();
    let config = Arc::new(
        config(Some(3), Some(3))
            .with_stream_credit(Some(6))
            .with_reserved_streams(Some(2)),
    );
    assert!(config.fits(6).is_err());
    assert!(config.fits(8).is_ok());
    assert_eq!(ResumeConfig::default().reserved_for(33), 6);
    let (link, carriers) = FakeLink::new();
    let acceptor = Acceptor::new(
        link.changes.subscribe(),
        Arc::clone(&config),
        ledger(&config),
    );
    let mut streams = serve_kinds(acceptor, carriers);
    let opener: Arc<dyn Opener> = Arc::new(LinkOpener(Arc::clone(&link)));
    let open_kind = |kind| {
        open(
            Arc::clone(&opener),
            link.changes.subscribe(),
            Arc::clone(&config),
            kind,
            ledger(&config),
        )
    };
    let mut open_streams = Vec::new();
    for kind in [SESSION, SESSION, FORWARD, FORWARD] {
        open_streams.push(open_kind(kind).await.unwrap());
        open_streams.push(streams.recv().await.unwrap().1);
    }
    assert_eq!(open_streams.len(), 8);
    // Four streams fill a credit of six with two reserved.
    let busy = open_kind(SESSION).await.unwrap_err();
    assert_eq!(busy.kind(), io::ErrorKind::ConnectionRefused);
    // A credit the routes report replaces the configured one.
    let acceptor = Acceptor::new(
        link.changes.subscribe(),
        Arc::clone(&config),
        ledger(&config),
    )
    .with_stream_credit(|| Some(100));
    assert_eq!(acceptor.stream_budget(), Some(98));
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// The tag of the implementation the fixtures come from.
const TAG: [u8; 4] = *b"BRS1";

/// The wire bytes, byte for byte as the implementation this one replaces
/// (bmux's `BRS1` streams) wrote them, with that tag.
#[test_log::test]
fn the_wire_matches_the_fixtures() {
    let id: StreamId = std::array::from_fn(|index| u8::try_from(index + 1).unwrap());
    let fixture = |name: &str| {
        FIXTURES
            .iter()
            .find(|(known, _)| *known == name)
            .map_or_else(
                || panic!("no fixture {name}"),
                |(_, bytes)| (*bytes).to_owned(),
            )
    };
    assert_eq!(
        hex(&Header::new_stream(SESSION, SESSION, id).encode(TAG)),
        fixture("new_session")
    );
    assert_eq!(
        hex(&Header::new_stream(FORWARD, SESSION, id).encode(TAG)),
        fixture("new_forward")
    );
    assert_eq!(
        hex(&Header {
            op: OP_RESUME,
            id,
            received: 0x0102_0304_0506_0708,
            kind: 0,
        }
        .encode(TAG)),
        fixture("resume")
    );
    assert_eq!(hex(&Header::kinds().encode(TAG)), fixture("kinds"));
    for status in 0..4 {
        assert_eq!(
            hex(&wire::reply(status, 0x1122_3344_5566_7788)),
            fixture(&format!("reply{status}"))
        );
    }
    let frames = [
        (
            "data",
            Frame::Data {
                offset: 0x0a0b,
                bytes: b"hello".to_vec(),
            },
        ),
        (
            "ack",
            Frame::Ack {
                delivered: 42,
                end: true,
            },
        ),
        (
            "ack_open",
            Frame::Ack {
                delivered: 7,
                end: false,
            },
        ),
        ("end", Frame::End { offset: 9 }),
        ("reset", Frame::Reset),
    ];
    for (name, frame) in frames {
        assert_eq!(hex(&frame.encode()), fixture(name), "{name}");
    }
}

/// An acceptor answers which kinds it takes as the fixtures say: the
/// answer an acceptor taking sessions (and forwards) wrote.
#[test_log::test(switchy_async::test)]
async fn the_kinds_answer_matches_the_fixtures() {
    for (sessions_only, name) in [(true, "kinds_answer1"), (false, "kinds_answer2")] {
        let config = Arc::new(
            config(Some(20), Some(6)).with_tag(*b"BRS1").with_kind(
                StreamKind::new(FORWARD, "forward")
                    .with_window(FORWARD_WINDOW)
                    .with_accept((!sessions_only).then_some(6)),
            ),
        );
        let (_changes_tx, changes) = watch::channel(0);
        let acceptor = Acceptor::new(changes, Arc::clone(&config), ledger(&config));
        let (near, far) = duplex(4096);
        let (mut near_read, mut near_write) = split(near);
        let (far_read, far_write) = split(far);
        near_write
            .write_all(&Header::kinds().encode(config.tag))
            .await
            .unwrap();
        let carrier = Carrier {
            route: 1,
            send: Box::pin(far_write),
            recv: Box::pin(far_read),
        };
        assert!(acceptor.accept(carrier).await.unwrap().is_none());
        let mut answer = Vec::new();
        near_read.read_to_end(&mut answer).await.unwrap();
        let expected = FIXTURES
            .iter()
            .find(|(known, _)| *known == name)
            .map(|(_, bytes)| *bytes);
        assert_eq!(Some(hex(&answer).as_str()), expected, "{name}");
    }
}

/// Captured from bmux's `transport::resume` (the `BRS1` streams this module
/// replaces) before it was removed; the stream id is `01..10`.
const FIXTURES: &[(&str, &str)] = &[
    (
        "new_session",
        "42525331000102030405060708090a0b0c0d0e0f100000000000000000",
    ),
    (
        "new_forward",
        "42525331020102030405060708090a0b0c0d0e0f10000000000000000001",
    ),
    (
        "resume",
        "42525331010102030405060708090a0b0c0d0e0f100102030405060708",
    ),
    (
        "kinds",
        "4252533103000000000000000000000000000000000000000000000000",
    ),
    ("reply0", "001122334455667788"),
    ("reply1", "011122334455667788"),
    ("reply2", "021122334455667788"),
    ("reply3", "031122334455667788"),
    ("data", "010000000000000a0b0000000568656c6c6f"),
    ("ack", "02000000000000002a01"),
    ("ack_open", "02000000000000000700"),
    ("end", "030000000000000009"),
    ("reset", "04"),
    ("kinds_answer1", "0000000000000000000100"),
    ("kinds_answer2", "000000000000000000020001"),
];
