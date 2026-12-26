//! Streams as a link hands them out: the backend's, counted per route, so
//! the link knows how many are open on each route (to drain it) and how many
//! bytes moved and how often writers waited (to measure it).

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use switchy_thread::sync::Arc;
use switchy_thread::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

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

/// A link's writers holding data back for their peer ([`HoldBack`]): how many
/// hold back now, and how many times one began to.
#[derive(Debug, Default)]
pub struct HeldBack {
    held: AtomicU64,
    reports: AtomicU64,
}

impl HeldBack {
    /// How many writers hold data back now, and how many times one began to
    /// (ever).
    pub fn read(&self) -> (u64, u64) {
        (
            self.held.load(Ordering::Relaxed),
            self.reports.load(Ordering::Relaxed),
        )
    }
}

/// A writer's report that it holds data back for its peer.
///
/// The writer has more to send, but sends no more until the peer
/// acknowledges what it sent (an application pacing itself by its peer's
/// credit, say), so its writes never wait on the route and the route does
/// not see the demand. A link counts a
/// route with a writer holding back, and carrying at least
/// [`MeterSettings::min_waiting_rate`](crate::MeterSettings::min_waiting_rate),
/// as under demand, as it does a route a writer waits on (see the meter's
/// notes in [`crate::link`]). A report goes to the link's current route.
///
/// Made by [`Link::hold_back`](crate::Link::hold_back); dropping it stops
/// holding back.
#[derive(Debug)]
pub struct HoldBack {
    state: Arc<HeldBack>,
    held: switchy_thread::sync::atomic::AtomicBool,
}

impl HoldBack {
    /// A report counted in `state`, not holding back.
    pub(crate) const fn new(state: Arc<HeldBack>) -> Self {
        Self {
            state,
            held: switchy_thread::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Report whether the writer holds data back now.
    pub fn set(&self, held: bool) {
        if self.held.swap(held, Ordering::AcqRel) == held {
            return;
        }
        if held {
            self.state.held.fetch_add(1, Ordering::Relaxed);
            self.state.reports.fetch_add(1, Ordering::Relaxed);
        } else {
            self.state.held.fetch_sub(1, Ordering::Relaxed);
        }
    }

    /// Whether it reports holding data back.
    #[must_use]
    pub fn is_held(&self) -> bool {
        self.held.load(Ordering::Acquire)
    }
}

impl Drop for HoldBack {
    fn drop(&mut self) {
        self.set(false);
    }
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

#[cfg(test)]
mod tests {
    use switchy_thread::sync::Arc;

    use super::{HeldBack, HoldBack};

    #[test_log::test]
    fn a_hold_back_counts_while_held_and_each_time_it_begins() {
        let state = Arc::new(HeldBack::default());
        let first = HoldBack::new(state.clone());
        let second = HoldBack::new(state.clone());
        first.set(true);
        first.set(true);
        assert_eq!(state.read(), (1, 1));
        second.set(true);
        first.set(false);
        assert_eq!(state.read(), (1, 2));
        assert!(!first.is_held() && second.is_held());
        first.set(true);
        assert_eq!(state.read(), (2, 3));
        // Dropping a report stops it holding back.
        drop(first);
        drop(second);
        assert_eq!(state.read(), (0, 3));
    }
}
