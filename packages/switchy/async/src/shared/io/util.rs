//! Readers, writers and adapters over the I/O traits, as Tokio's `io` utilities.

use std::{
    collections::VecDeque,
    fmt,
    io::{self, IoSlice, SeekFrom},
    pin::Pin,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Waker, ready},
};

use super::{AsyncBufRead, AsyncRead, AsyncSeek, AsyncWrite, ReadBuf};

const DEFAULT_BUF_SIZE: usize = 8 * 1024;

/// Buffers the reads of `R`.
pub struct BufReader<R> {
    inner: R,
    buf: Box<[u8]>,
    pos: usize,
    cap: usize,
}

impl<R> BufReader<R> {
    /// Wraps `inner` with an 8 KiB buffer.
    pub fn new(inner: R) -> Self {
        Self::with_capacity(DEFAULT_BUF_SIZE, inner)
    }

    /// Wraps `inner` with a buffer of `capacity` bytes.
    pub fn with_capacity(capacity: usize, inner: R) -> Self {
        Self {
            inner,
            buf: vec![0; capacity].into_boxed_slice(),
            pos: 0,
            cap: 0,
        }
    }

    /// The wrapped reader.
    pub const fn get_ref(&self) -> &R {
        &self.inner
    }

    /// The wrapped reader (reading from it directly skips the buffer).
    pub const fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }

    /// The wrapped reader, pinned.
    #[must_use]
    pub const fn get_pin_mut(self: Pin<&mut Self>) -> Pin<&mut R>
    where
        R: Unpin,
    {
        Pin::new(&mut self.get_mut().inner)
    }

    /// The wrapped reader; buffered data is lost.
    pub fn into_inner(self) -> R {
        self.inner
    }

    /// The buffered data not read yet.
    pub fn buffer(&self) -> &[u8] {
        &self.buf[self.pos..self.cap]
    }
}

impl<R: fmt::Debug> fmt::Debug for BufReader<R> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BufReader")
            .field("inner", &self.inner)
            .field("buffered", &(self.cap - self.pos))
            .finish_non_exhaustive()
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for BufReader<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        // Bypass the buffer for a large read into an empty one.
        if self.pos == self.cap && buf.remaining() >= self.buf.len() {
            let res = ready!(Pin::new(&mut self.inner).poll_read(cx, buf));
            self.pos = 0;
            self.cap = 0;
            return Poll::Ready(res);
        }
        let available = ready!(self.as_mut().poll_fill_buf(cx))?;
        let amt = available.len().min(buf.remaining());
        buf.put_slice(&available[..amt]);
        self.consume(amt);
        Poll::Ready(Ok(()))
    }
}

impl<R: AsyncRead + Unpin> AsyncBufRead for BufReader<R> {
    fn poll_fill_buf(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        let this = self.get_mut();
        if this.pos >= this.cap {
            let mut read_buf = ReadBuf::new(&mut this.buf);
            ready!(Pin::new(&mut this.inner).poll_read(cx, &mut read_buf))?;
            this.cap = read_buf.filled().len();
            this.pos = 0;
        }
        Poll::Ready(Ok(&this.buf[this.pos..this.cap]))
    }

    fn consume(self: Pin<&mut Self>, amt: usize) {
        let this = self.get_mut();
        this.pos = (this.pos + amt).min(this.cap);
    }
}

impl<R: AsyncWrite + Unpin> AsyncWrite for BufReader<R> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

/// Seeking discards the buffer; a seek from the current position counts from the position
/// of the data read so far, not of what was buffered ahead (as Tokio's `BufReader`).
impl<R: AsyncRead + AsyncSeek + Unpin> AsyncSeek for BufReader<R> {
    fn start_seek(self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        let this = self.get_mut();
        let position = match position {
            SeekFrom::Current(offset) => {
                let ahead = i64::try_from(this.cap - this.pos)
                    .map_err(|_| io::Error::other("buffer larger than a seek offset"))?;
                SeekFrom::Current(offset.checked_sub(ahead).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "seek offset overflows")
                })?)
            }
            other => other,
        };
        Pin::new(&mut this.inner).start_seek(position)?;
        this.pos = 0;
        this.cap = 0;
        Ok(())
    }

    fn poll_complete(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Pin::new(&mut self.get_mut().inner).poll_complete(cx)
    }
}

/// Buffers the writes of `W`; data reaches `W` on flush, shutdown or when the buffer fills.
pub struct BufWriter<W> {
    inner: W,
    buf: Vec<u8>,
    written: usize,
    capacity: usize,
    /// A seek started but not passed on yet (the buffer is flushed first).
    seek: Option<SeekFrom>,
}

impl<W> BufWriter<W> {
    /// Wraps `inner` with an 8 KiB buffer.
    pub fn new(inner: W) -> Self {
        Self::with_capacity(DEFAULT_BUF_SIZE, inner)
    }

    /// Wraps `inner` with a buffer of `capacity` bytes.
    pub fn with_capacity(capacity: usize, inner: W) -> Self {
        Self {
            inner,
            buf: Vec::with_capacity(capacity),
            written: 0,
            capacity,
            seek: None,
        }
    }

    /// The wrapped writer.
    pub const fn get_ref(&self) -> &W {
        &self.inner
    }

    /// The wrapped writer.
    pub const fn get_mut(&mut self) -> &mut W {
        &mut self.inner
    }

    /// The wrapped writer; unflushed data is lost.
    pub fn into_inner(self) -> W {
        self.inner
    }

    /// The buffered data not written yet.
    pub fn buffer(&self) -> &[u8] {
        &self.buf[self.written..]
    }
}

impl<W: AsyncWrite + Unpin> BufWriter<W> {
    fn flush_buf(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.written < self.buf.len() {
            let n = ready!(Pin::new(&mut self.inner).poll_write(cx, &self.buf[self.written..]))?;
            if n == 0 {
                return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
            }
            self.written += n;
        }
        self.buf.clear();
        self.written = 0;
        Poll::Ready(Ok(()))
    }
}

impl<W: fmt::Debug> fmt::Debug for BufWriter<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BufWriter")
            .field("inner", &self.inner)
            .field("buffered", &(self.buf.len() - self.written))
            .finish_non_exhaustive()
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for BufWriter<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if this.buf.len() + buf.len() > this.capacity {
            ready!(this.flush_buf(cx))?;
        }
        if buf.len() >= this.capacity {
            return Pin::new(&mut this.inner).poll_write(cx, buf);
        }
        this.buf.extend_from_slice(buf);
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        ready!(this.flush_buf(cx))?;
        Pin::new(&mut this.inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        ready!(this.flush_buf(cx))?;
        Pin::new(&mut this.inner).poll_shutdown(cx)
    }
}

/// Seeking writes out (and flushes) the buffered data first, then seeks `W`.
impl<W: AsyncWrite + AsyncSeek + Unpin> AsyncSeek for BufWriter<W> {
    fn start_seek(self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        let this = self.get_mut();
        if this.seek.is_some() {
            return Err(io::Error::other("a seek is already in progress"));
        }
        this.seek = Some(position);
        Ok(())
    }

    fn poll_complete(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        let this = self.get_mut();
        if let Some(position) = this.seek {
            ready!(this.flush_buf(cx))?;
            // And wait for `W` to finish those writes: a writer with operations in flight
            // (Tokio's files) refuses to start a seek.
            ready!(Pin::new(&mut this.inner).poll_flush(cx))?;
            this.seek = None;
            Pin::new(&mut this.inner).start_seek(position)?;
        }
        Pin::new(&mut this.inner).poll_complete(cx)
    }
}

impl<W: AsyncRead + Unpin> AsyncRead for BufWriter<W> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_read(cx, buf)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Splits a reader-writer into a read half and a write half that can be used from separate
/// tasks.
pub fn split<T: AsyncRead + AsyncWrite>(stream: T) -> (ReadHalf<T>, WriteHalf<T>) {
    let inner = Arc::new(Mutex::new(stream));
    (
        ReadHalf {
            inner: Arc::clone(&inner),
        },
        WriteHalf { inner },
    )
}

/// The read half of [`split`].
pub struct ReadHalf<T> {
    inner: Arc<Mutex<T>>,
}

/// The write half of [`split`].
pub struct WriteHalf<T> {
    inner: Arc<Mutex<T>>,
}

impl<T> ReadHalf<T> {
    /// Whether `other` is the write half split from the same stream.
    #[must_use]
    pub fn is_pair_of(&self, other: &WriteHalf<T>) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    /// Joins the halves back into the stream.
    ///
    /// # Panics
    ///
    /// * If `write` is not the other half of this one
    pub fn unsplit(self, write: WriteHalf<T>) -> T {
        assert!(self.is_pair_of(&write), "unrelated split halves");
        drop(write);
        let mutex = Arc::try_unwrap(self.inner)
            .ok()
            .expect("both halves were given back");
        mutex.into_inner().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<T> fmt::Debug for ReadHalf<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadHalf").finish_non_exhaustive()
    }
}

impl<T> fmt::Debug for WriteHalf<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WriteHalf").finish_non_exhaustive()
    }
}

impl<T: AsyncRead> AsyncRead for ReadHalf<T> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let mut guard = lock(&self.inner);
        // SAFETY: the stream lives in the `Arc` allocation, which never moves it, and it is only
        // reached through this lock.
        let stream = unsafe { Pin::new_unchecked(&mut *guard) };
        stream.poll_read(cx, buf)
    }
}

impl<T: AsyncWrite> AsyncWrite for WriteHalf<T> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut guard = lock(&self.inner);
        // SAFETY: as in `ReadHalf::poll_read`.
        unsafe { Pin::new_unchecked(&mut *guard) }.poll_write(cx, buf)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let mut guard = lock(&self.inner);
        // SAFETY: as in `ReadHalf::poll_read`.
        unsafe { Pin::new_unchecked(&mut *guard) }.poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        lock(&self.inner).is_write_vectored()
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut guard = lock(&self.inner);
        // SAFETY: as in `ReadHalf::poll_read`.
        unsafe { Pin::new_unchecked(&mut *guard) }.poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let mut guard = lock(&self.inner);
        // SAFETY: as in `ReadHalf::poll_read`.
        unsafe { Pin::new_unchecked(&mut *guard) }.poll_shutdown(cx)
    }
}

/// One direction of a [`DuplexStream`] pair.
#[derive(Debug)]
struct Pipe {
    buffer: VecDeque<u8>,
    max: usize,
    /// The writer shut down or was dropped (reads drain, then end).
    write_closed: bool,
    /// The reader was dropped (writes fail).
    read_closed: bool,
    read_waker: Option<Waker>,
    write_waker: Option<Waker>,
}

impl Pipe {
    const fn new(max: usize) -> Self {
        Self {
            buffer: VecDeque::new(),
            max,
            write_closed: false,
            read_closed: false,
            read_waker: None,
            write_waker: None,
        }
    }

    const fn close_write(&mut self) -> Option<Waker> {
        self.write_closed = true;
        self.read_waker.take()
    }

    const fn close_read(&mut self) -> Option<Waker> {
        self.read_closed = true;
        self.write_waker.take()
    }
}

/// One end of an in-memory, bidirectional byte stream ([`duplex`]).
///
/// What one end writes the other reads, through a buffer of at most the given size per
/// direction. Dropping an end ends the other's reads (after the buffered data) and fails its
/// writes.
#[derive(Debug)]
pub struct DuplexStream {
    read: Arc<Mutex<Pipe>>,
    write: Arc<Mutex<Pipe>>,
}

/// A connected pair of in-memory streams, each direction buffering at most `max_buf_size`
/// bytes.
#[must_use]
pub fn duplex(max_buf_size: usize) -> (DuplexStream, DuplexStream) {
    let one = Arc::new(Mutex::new(Pipe::new(max_buf_size)));
    let two = Arc::new(Mutex::new(Pipe::new(max_buf_size)));
    (
        DuplexStream {
            read: Arc::clone(&one),
            write: Arc::clone(&two),
        },
        DuplexStream {
            read: two,
            write: one,
        },
    )
}

impl Drop for DuplexStream {
    fn drop(&mut self) {
        let a = lock(&self.write).close_write();
        let b = lock(&self.read).close_read();
        if let Some(waker) = a {
            waker.wake();
        }
        if let Some(waker) = b {
            waker.wake();
        }
    }
}

impl AsyncRead for DuplexStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let mut pipe = lock(&self.read);
        if pipe.buffer.is_empty() {
            if pipe.write_closed {
                return Poll::Ready(Ok(()));
            }
            pipe.read_waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let n = pipe.buffer.len().min(buf.remaining());
        let (a, b) = pipe.buffer.as_slices();
        let first = a.len().min(n);
        buf.put_slice(&a[..first]);
        buf.put_slice(&b[..n - first]);
        pipe.buffer.drain(..n);
        let waker = pipe.write_waker.take();
        drop(pipe);
        if let Some(waker) = waker {
            waker.wake();
        }
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for DuplexStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let mut pipe = lock(&self.write);
        if pipe.read_closed || pipe.write_closed {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        let room = pipe.max.saturating_sub(pipe.buffer.len());
        if room == 0 {
            pipe.write_waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let n = room.min(buf.len());
        pipe.buffer.extend(&buf[..n]);
        let waker = pipe.read_waker.take();
        drop(pipe);
        if let Some(waker) = waker {
            waker.wake();
        }
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        let waker = lock(&self.write).close_write();
        if let Some(waker) = waker {
            waker.wake();
        }
        Poll::Ready(Ok(()))
    }
}

/// Copies everything `reader` yields into `writer`, returning how many bytes were copied.
///
/// # Errors
///
/// * An I/O error of either side
pub async fn copy<R, W>(reader: &mut R, writer: &mut W) -> io::Result<u64>
where
    R: AsyncRead + Unpin + ?Sized,
    W: AsyncWrite + Unpin + ?Sized,
{
    let mut buf = vec![0_u8; DEFAULT_BUF_SIZE];
    let mut total = 0_u64;
    loop {
        let n = super::AsyncReadExt::read(reader, &mut buf).await?;
        if n == 0 {
            super::AsyncWriteExt::flush(writer).await?;
            return Ok(total);
        }
        super::AsyncWriteExt::write_all(writer, &buf[..n]).await?;
        total += n as u64;
    }
}

/// A reader that is always at end of stream.
#[derive(Debug, Default, Clone, Copy)]
pub struct Empty;

/// A reader that is always at end of stream.
#[must_use]
pub const fn empty() -> Empty {
    Empty
}

impl AsyncRead for Empty {
    fn poll_read(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        _buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncBufRead for Empty {
    fn poll_fill_buf(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<&[u8]>> {
        Poll::Ready(Ok(&[]))
    }

    fn consume(self: Pin<&mut Self>, _amt: usize) {}
}

/// A writer that discards everything.
#[derive(Debug, Default, Clone, Copy)]
pub struct Sink;

/// A writer that discards everything.
#[must_use]
pub const fn sink() -> Sink {
    Sink
}

impl AsyncWrite for Sink {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

/// A reader and a writer joined into one value ([`join`]).
#[derive(Debug)]
pub struct Join<R, W> {
    reader: R,
    writer: W,
}

/// Joins `reader` and `writer` into one reader-writer.
pub const fn join<R, W>(reader: R, writer: W) -> Join<R, W> {
    Join { reader, writer }
}

impl<R, W> Join<R, W> {
    /// The two parts.
    pub fn into_inner(self) -> (R, W) {
        (self.reader, self.writer)
    }

    /// The reader.
    pub const fn reader(&self) -> &R {
        &self.reader
    }

    /// The writer.
    pub const fn writer(&self) -> &W {
        &self.writer
    }
}

impl<R: AsyncRead + Unpin, W: Unpin> AsyncRead for Join<R, W> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().reader).poll_read(cx, buf)
    }
}

impl<R: Unpin, W: AsyncWrite + Unpin> AsyncWrite for Join<R, W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().writer).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().writer).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().writer).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Poll, Waker},
    };

    use super::*;
    use crate::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _};

    fn block_on<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
                return value;
            }
        }
    }

    #[test]
    fn buf_writer_seeks_after_writing_out_its_buffer() {
        use crate::io::AsyncSeekExt as _;
        let mut writer = BufWriter::new(std::io::Cursor::new(vec![0_u8; 8]));
        block_on(async {
            writer.write_all(b"ab").await.unwrap();
            assert_eq!(writer.seek(SeekFrom::Start(5)).await.unwrap(), 5);
            writer.write_all(b"cd").await.unwrap();
            writer.flush().await.unwrap();
        });
        assert_eq!(writer.into_inner().into_inner(), b"ab\0\0\0cd\0");
    }

    #[test]
    fn buf_reader_seeks_from_what_was_read_not_what_was_buffered() {
        use crate::io::AsyncSeekExt as _;
        let mut reader = BufReader::new(std::io::Cursor::new(b"0123456789".to_vec()));
        block_on(async {
            let mut two = [0; 2];
            reader.read_exact(&mut two).await.unwrap();
            assert_eq!(&two, b"01");
            // The whole input is buffered; the position is still 2.
            assert_eq!(reader.seek(SeekFrom::Current(3)).await.unwrap(), 5);
            reader.read_exact(&mut two).await.unwrap();
            assert_eq!(&two, b"56");
            assert_eq!(reader.seek(SeekFrom::Start(1)).await.unwrap(), 1);
            reader.read_exact(&mut two).await.unwrap();
            assert_eq!(&two, b"12");
        });
    }

    #[test]
    fn duplex_carries_bytes_both_ways_and_ends_on_drop() {
        let (mut a, mut b) = duplex(64);
        block_on(async {
            a.write_all(b"ping").await.unwrap();
            let mut buf = [0; 4];
            b.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"ping");
            b.write_all(b"pong").await.unwrap();
            drop(b);
            let mut rest = Vec::new();
            a.read_to_end(&mut rest).await.unwrap();
            assert_eq!(rest, b"pong");
            assert!(a.write_all(b"x").await.is_err());
        });
    }

    #[test]
    fn duplex_write_waits_for_room() {
        let (mut a, _b) = duplex(2);
        let mut cx = Context::from_waker(Waker::noop());
        let mut write = pin!(a.write_all(b"abc"));
        assert!(write.as_mut().poll(&mut cx).is_pending());
    }

    #[test]
    fn buf_reader_reads_lines() {
        let data: &[u8] = b"one\ntwo\r\nthree";
        let mut lines = BufReader::new(data).lines();
        block_on(async {
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("one"));
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("two"));
            assert_eq!(lines.next_line().await.unwrap().as_deref(), Some("three"));
            assert_eq!(lines.next_line().await.unwrap(), None);
        });
    }

    #[test]
    fn split_halves_unsplit() {
        let (a, mut b) = duplex(16);
        let (mut read, mut write) = split(a);
        block_on(async {
            write.write_all(b"hi").await.unwrap();
            let mut buf = [0; 2];
            b.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"hi");
            b.write_all(b"yo").await.unwrap();
            read.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"yo");
        });
        let _stream = read.unsplit(write);
    }

    #[test]
    fn copy_moves_everything() {
        let mut data: &[u8] = b"copy me";
        let mut out = Vec::new();
        let n = block_on(copy(&mut data, &mut out)).unwrap();
        assert_eq!(n, 7);
        assert_eq!(out, b"copy me");
    }
}
