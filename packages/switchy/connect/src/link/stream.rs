//! Streams as a link hands them out: the backend's, counted per route, so
//! the link knows how many are open on each route (to drain it) and how many
//! bytes moved and how often writers waited (to measure it).

use std::io;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll};

use switchy_async::io::{AsyncRead, AsyncWrite, ReadBuf};
use switchy_p2p::{RecvStream, SendStream, Stopped};

use crate::backend::{BoxRecvStream, BoxSendStream};
use crate::observe::TrafficCounts;

/// A route's counters.
#[derive(Debug, Default)]
pub struct Counters {
    /// Bytes written by the application on the route's streams.
    pub sent: AtomicU64,
    /// Bytes read by the application from the route's streams.
    pub received: AtomicU64,
    /// Writes that had to wait (the route did not take the bytes at once):
    /// demand the route is not keeping up with.
    pub blocked: AtomicU64,
    /// Streams whose writer is waiting now (its latest write had to wait
    /// and has not gone through since): demand that [`Self::blocked`]
    /// misses while a stalled writer is not woken to try again.
    pub waiting: AtomicU64,
    /// Streams open on it (a stream is open until both its halves are dropped).
    pub open: AtomicUsize,
    /// Streams this side opened on it, ever.
    pub opened: AtomicU64,
    /// Streams this side accepted on it, ever.
    pub accepted: AtomicU64,
    /// Datagrams the link sent on it.
    pub datagrams_sent: AtomicU64,
    /// Datagrams the link read from it.
    pub datagrams_received: AtomicU64,
    /// Totals its bytes also count toward as they move (its link's, its
    /// backend's), so those never miss bytes of a route that is gone.
    pub totals: Vec<Arc<ByteTotals>>,
}

/// Bytes moved, counted as they move, across routes.
#[derive(Debug, Default)]
pub struct ByteTotals {
    /// Bytes written by the application.
    pub sent: AtomicU64,
    /// Bytes read by the application.
    pub received: AtomicU64,
}

impl Counters {
    /// A route's counters, its bytes also counted in `totals`.
    pub fn new(totals: Vec<Arc<ByteTotals>>) -> Self {
        Self {
            totals,
            ..Self::default()
        }
    }

    fn add_sent(&self, bytes: u64) {
        self.sent.fetch_add(bytes, Ordering::Relaxed);
        for totals in &self.totals {
            totals.sent.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    fn add_received(&self, bytes: u64) {
        self.received.fetch_add(bytes, Ordering::Relaxed);
        for totals in &self.totals {
            totals.received.fetch_add(bytes, Ordering::Relaxed);
        }
    }

    /// What went over the route so far.
    pub fn traffic(&self) -> TrafficCounts {
        TrafficCounts {
            streams_open: self.open.load(Ordering::Acquire) as u64,
            streams_opened: self.opened.load(Ordering::Acquire),
            streams_accepted: self.accepted.load(Ordering::Acquire),
            bytes_sent: self.sent.load(Ordering::Relaxed),
            bytes_received: self.received.load(Ordering::Relaxed),
            datagrams_sent: self.datagrams_sent.load(Ordering::Relaxed),
            datagrams_received: self.datagrams_received.load(Ordering::Relaxed),
        }
    }
}

/// `traffic` added to `total`.
pub const fn add_traffic(total: &mut TrafficCounts, traffic: &TrafficCounts) {
    total.streams_open += traffic.streams_open;
    total.streams_opened += traffic.streams_opened;
    total.streams_accepted += traffic.streams_accepted;
    total.bytes_sent += traffic.bytes_sent;
    total.bytes_received += traffic.bytes_received;
    total.datagrams_sent += traffic.datagrams_sent;
    total.datagrams_received += traffic.datagrams_received;
}

/// Held by both halves of a stream; the stream is open while it lives.
struct OpenGuard(Arc<Counters>);

impl Drop for OpenGuard {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A reservation of a stream slot on a route, taken before the stream is
/// opened, so a route being drained sees the stream before it exists.
pub struct Reservation(Option<Arc<OpenGuard>>);

impl Reservation {
    /// Reserve a slot on the route of `counters`.
    pub fn new(counters: &Arc<Counters>) -> Self {
        counters.open.fetch_add(1, Ordering::AcqRel);
        Self(Some(Arc::new(OpenGuard(counters.clone()))))
    }

    /// Wrap the stream opened with this reservation.
    pub fn wrap(
        mut self,
        send: BoxSendStream,
        recv: BoxRecvStream,
    ) -> (BoxSendStream, BoxRecvStream) {
        let guard = self
            .0
            .take()
            .unwrap_or_else(|| unreachable!("a reservation wraps once"));
        let counters = guard.0.clone();
        (
            Box::pin(CountedSend {
                inner: send,
                counters: counters.clone(),
                waiting: false,
                _guard: guard.clone(),
            }),
            Box::pin(CountedRecv {
                inner: recv,
                counters,
                _guard: guard,
            }),
        )
    }
}

struct CountedSend {
    inner: BoxSendStream,
    counters: Arc<Counters>,
    /// Whether it counts in [`Counters::waiting`].
    waiting: bool,
    _guard: Arc<OpenGuard>,
}

impl CountedSend {
    fn set_waiting(&mut self, waiting: bool) {
        if self.waiting != waiting {
            self.waiting = waiting;
            if waiting {
                self.counters.waiting.fetch_add(1, Ordering::Relaxed);
            } else {
                self.counters.waiting.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }
}

impl Drop for CountedSend {
    fn drop(&mut self) {
        self.set_waiting(false);
    }
}

impl AsyncWrite for CountedSend {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let poll = self.inner.as_mut().poll_write(cx, buf);
        match &poll {
            Poll::Ready(Ok(written)) => {
                self.counters.add_sent(*written as u64);
                self.set_waiting(false);
            }
            Poll::Pending => {
                self.counters.blocked.fetch_add(1, Ordering::Relaxed);
                self.set_waiting(true);
            }
            Poll::Ready(Err(_)) => self.set_waiting(false),
        }
        poll
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.inner.as_mut().poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.inner.as_mut().poll_shutdown(cx)
    }
}

impl SendStream for CountedSend {
    fn finish(&mut self) -> io::Result<()> {
        self.inner.finish()
    }

    fn reset(&mut self, code: u64) -> io::Result<()> {
        self.inner.reset(code)
    }

    fn stopped(&self) -> Stopped {
        self.inner.stopped()
    }
}

struct CountedRecv {
    inner: BoxRecvStream,
    counters: Arc<Counters>,
    _guard: Arc<OpenGuard>,
}

impl AsyncRead for CountedRecv {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buf.filled().len();
        let poll = self.inner.as_mut().poll_read(cx, buf);
        if matches!(poll, Poll::Ready(Ok(()))) {
            let read = buf.filled().len().saturating_sub(before);
            self.counters.add_received(read as u64);
        }
        poll
    }
}

impl RecvStream for CountedRecv {
    fn stop(&mut self, code: u64) -> io::Result<()> {
        self.inner.stop(code)
    }
}
