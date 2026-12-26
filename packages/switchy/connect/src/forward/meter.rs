//! Per-forward counters, and the reports and text made of them.

use std::fmt::{self, Write as _};
use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use switchy_thread::sync::atomic::{AtomicU64, Ordering};
use switchy_thread::sync::{Arc, Mutex, PoisonError, Weak};

use switchy_async::io::{AsyncRead, AsyncWrite, ReadBuf};

use super::ByteStream;

/// The way a forward went.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(rename_all = "snake_case"))]
#[non_exhaustive]
pub enum ForwardRoute {
    /// A resumable stream on a link: it follows the link between routes.
    Link,
    /// A plain stream (the fallback's, or one of a plain forward
    /// connection).
    Plain,
}

impl fmt::Display for ForwardRoute {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Link => "link",
            Self::Plain => "plain",
        })
    }
}

/// One forward: its target, its route and the bytes it carried.
///
/// Deserialized, a field it lacks (a report from an older version) is zero.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[non_exhaustive]
pub struct ForwardReport {
    /// The target it named (bytes that are not UTF-8 replaced with U+FFFD).
    pub target: String,
    /// The way it went.
    pub route: ForwardRoute,
    /// Whether it carries datagrams.
    #[cfg_attr(feature = "serde", serde(default))]
    pub datagrams: bool,
    /// Bytes this side wrote to it (on the accepting side: what the target
    /// sent back).
    #[cfg_attr(feature = "serde", serde(default))]
    pub bytes_sent: u64,
    /// Bytes this side read from it.
    #[cfg_attr(feature = "serde", serde(default))]
    pub bytes_received: u64,
}

/// One side's forwards: the live ones, and counts since the start.
///
/// Deserialized, a field it lacks (a report from an older version) is zero.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "serde", serde(default))]
#[non_exhaustive]
pub struct ForwardingReport {
    /// Forwards open now.
    pub open: u64,
    /// Forwards opened (joined to their target) since the start.
    pub opened: u64,
    /// Forwards refused (busy ones included).
    pub refused: u64,
    /// Of those, refused as busy.
    pub busy: u64,
    /// Bytes written to forwards, every one together.
    pub bytes_sent: u64,
    /// Bytes read from forwards, every one together.
    pub bytes_received: u64,
    /// The open ones.
    pub forwards: Vec<ForwardReport>,
}

/// Write `text` with every control character replaced with U+FFFD: a
/// target is a peer's choice, and must not drive the reader's terminal.
fn write_printable(formatter: &mut fmt::Formatter<'_>, text: &str) -> fmt::Result {
    for character in text.chars() {
        formatter.write_char(if character.is_control() {
            '\u{fffd}'
        } else {
            character
        })?;
    }
    Ok(())
}

/// `512 B`, `1.5 kB`, `2.0 MB`, `3.1 GB`.
fn bytes(count: u64) -> String {
    const UNITS: [(u64, &str); 3] = [(1_000_000_000, "GB"), (1_000_000, "MB"), (1_000, "kB")];
    for (size, unit) in UNITS {
        if count >= size {
            let tenths = count / (size / 10);
            return format!("{}.{} {unit}", tenths / 10, tenths % 10);
        }
    }
    format!("{count} B")
}

impl fmt::Display for ForwardReport {
    /// `api over link: sent 1.2 kB, received 340 B`, with `(datagrams)`
    /// after the route for a UDP target's.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_printable(formatter, &self.target)?;
        write!(formatter, " over {}", self.route)?;
        if self.datagrams {
            formatter.write_str(" (datagrams)")?;
        }
        write!(
            formatter,
            ": sent {}, received {}",
            bytes(self.bytes_sent),
            bytes(self.bytes_received)
        )
    }
}

impl fmt::Display for ForwardingReport {
    /// `forwards: 1 open, 4 opened, 2 refused (1 busy); sent 3.0 kB,
    /// received 120 B`, then each open forward on a line of its own,
    /// indented.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "forwards: {} open, {} opened, {} refused ({} busy); sent {}, received {}",
            self.open,
            self.opened,
            self.refused,
            self.busy,
            bytes(self.bytes_sent),
            bytes(self.bytes_received)
        )?;
        for forward in &self.forwards {
            write!(formatter, "\n  {forward}")?;
        }
        Ok(())
    }
}

/// Counts since the start.
#[derive(Debug, Default)]
struct Totals {
    opened: AtomicU64,
    refused: AtomicU64,
    busy: AtomicU64,
    sent: AtomicU64,
    received: AtomicU64,
}

/// One forward's counters.
#[derive(Debug)]
pub struct Meter {
    target: Vec<u8>,
    route: ForwardRoute,
    datagrams: bool,
    sent: AtomicU64,
    received: AtomicU64,
    totals: Option<Arc<Totals>>,
}

impl Meter {
    /// A meter of its own, counted nowhere else.
    pub fn new(target: &[u8], route: ForwardRoute, datagrams: bool) -> Arc<Self> {
        Arc::new(Self {
            target: target.to_vec(),
            route,
            datagrams,
            sent: AtomicU64::new(0),
            received: AtomicU64::new(0),
            totals: None,
        })
    }

    fn sent(&self, count: usize) {
        let count = u64::try_from(count).unwrap_or(u64::MAX);
        self.sent.fetch_add(count, Ordering::Relaxed);
        if let Some(totals) = &self.totals {
            totals.sent.fetch_add(count, Ordering::Relaxed);
        }
    }

    fn received(&self, count: usize) {
        let count = u64::try_from(count).unwrap_or(u64::MAX);
        self.received.fetch_add(count, Ordering::Relaxed);
        if let Some(totals) = &self.totals {
            totals.received.fetch_add(count, Ordering::Relaxed);
        }
    }

    fn report(&self) -> ForwardReport {
        ForwardReport {
            target: String::from_utf8_lossy(&self.target).into_owned(),
            route: self.route.clone(),
            datagrams: self.datagrams,
            bytes_sent: self.sent.load(Ordering::Relaxed),
            bytes_received: self.received.load(Ordering::Relaxed),
        }
    }
}

#[derive(Debug, Default)]
struct MetersInner {
    totals: Arc<Totals>,
    live: Mutex<Vec<Weak<Meter>>>,
}

/// One side's forwards' counters ([`ForwardingReport`]).
#[derive(Clone, Debug, Default)]
pub struct Meters {
    inner: Arc<MetersInner>,
}

impl Meters {
    fn live(&self) -> switchy_thread::sync::MutexGuard<'_, Vec<Weak<Meter>>> {
        self.inner
            .live
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// A meter for a forward to `target` that just opened.
    pub fn open(&self, target: &[u8], route: ForwardRoute, datagrams: bool) -> Arc<Meter> {
        self.inner.totals.opened.fetch_add(1, Ordering::Relaxed);
        let meter = Arc::new(Meter {
            target: target.to_vec(),
            route,
            datagrams,
            sent: AtomicU64::new(0),
            received: AtomicU64::new(0),
            totals: Some(Arc::clone(&self.inner.totals)),
        });
        let mut live = self.live();
        live.retain(|meter| meter.strong_count() > 0);
        live.push(Arc::downgrade(&meter));
        drop(live);
        meter
    }

    /// A forward was refused.
    pub fn refused(&self) {
        self.inner.totals.refused.fetch_add(1, Ordering::Relaxed);
    }

    /// A forward was refused as busy.
    pub fn busy(&self) {
        self.refused();
        self.inner.totals.busy.fetch_add(1, Ordering::Relaxed);
    }

    pub fn report(&self) -> ForwardingReport {
        let forwards: Vec<ForwardReport> = self
            .live()
            .iter()
            .filter_map(Weak::upgrade)
            .map(|meter| meter.report())
            .collect();
        let totals = &self.inner.totals;
        ForwardingReport {
            open: u64::try_from(forwards.len()).unwrap_or(u64::MAX),
            opened: totals.opened.load(Ordering::Relaxed),
            refused: totals.refused.load(Ordering::Relaxed),
            busy: totals.busy.load(Ordering::Relaxed),
            bytes_sent: totals.sent.load(Ordering::Relaxed),
            bytes_received: totals.received.load(Ordering::Relaxed),
            forwards,
        }
    }
}

/// `inner`, its bytes counted on `meter`: read ones as received, written
/// ones as sent.
pub struct Counted<S> {
    inner: S,
    meter: Arc<Meter>,
}

impl<S> Counted<S> {
    pub const fn new(inner: S, meter: Arc<Meter>) -> Self {
        Self { inner, meter }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Counted<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        let poll = Pin::new(&mut this.inner).poll_read(cx, buf);
        if matches!(poll, Poll::Ready(Ok(()))) {
            this.meter.received(buf.filled().len() - before);
        }
        poll
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Counted<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let poll = Pin::new(&mut this.inner).poll_write(cx, buf);
        if let Poll::Ready(Ok(written)) = poll {
            this.meter.sent(written);
        }
        poll
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// A forward's stream on the requesting side, its bytes metered
/// ([`Self::report`]).
pub struct ForwardStream(Counted<Box<dyn ByteStream>>);

impl ForwardStream {
    pub fn new(inner: Box<dyn ByteStream>, meter: Arc<Meter>) -> Self {
        Self(Counted::new(inner, meter))
    }

    /// The route it took.
    #[must_use]
    pub fn route(&self) -> ForwardRoute {
        self.0.meter.route.clone()
    }

    /// Its target, route and bytes so far.
    #[must_use]
    pub fn report(&self) -> ForwardReport {
        self.0.meter.report()
    }
}

impl fmt::Debug for ForwardStream {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ForwardStream")
            .field("report", &self.report())
            .finish()
    }
}

impl AsyncRead for ForwardStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_read(cx, buf)
    }
}

impl AsyncWrite for ForwardStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().0).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_shutdown(cx)
    }
}
