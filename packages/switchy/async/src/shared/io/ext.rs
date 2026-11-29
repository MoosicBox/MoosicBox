//! Extension traits with `async` helpers over the I/O traits, as Tokio's.

use std::{
    future::Future,
    io::{self, IoSlice, SeekFrom},
    marker::PhantomData,
    mem,
    pin::Pin,
    task::{Context, Poll, ready},
};

use super::{AsyncBufRead, AsyncRead, AsyncSeek, AsyncWrite, ReadBuf};

/// Helpers for [`AsyncRead`].
pub trait AsyncReadExt: AsyncRead {
    /// Reads some bytes into `buf`, returning how many (0 at end of stream).
    fn read<'a>(&'a mut self, buf: &'a mut [u8]) -> Read<'a, Self>
    where
        Self: Unpin,
    {
        Read { reader: self, buf }
    }

    /// Reads exactly `buf.len()` bytes.
    ///
    /// Fails with [`io::ErrorKind::UnexpectedEof`] if the stream ends first.
    fn read_exact<'a>(&'a mut self, buf: &'a mut [u8]) -> ReadExact<'a, Self>
    where
        Self: Unpin,
    {
        ReadExact {
            reader: self,
            buf,
            filled: 0,
        }
    }

    /// Reads to end of stream, appending to `buf`, returning how many bytes were read.
    fn read_to_end<'a>(&'a mut self, buf: &'a mut Vec<u8>) -> ReadToEnd<'a, Self>
    where
        Self: Unpin,
    {
        let start = buf.len();
        ReadToEnd {
            reader: self,
            buf,
            start,
        }
    }

    /// Reads to end of stream, appending UTF-8 text to `buf`.
    fn read_to_string<'a>(&'a mut self, buf: &'a mut String) -> ReadToString<'a, Self>
    where
        Self: Unpin,
    {
        let start = buf.len();
        ReadToString {
            reader: self,
            bytes: mem::take(buf).into_bytes(),
            out: buf,
            start,
        }
    }

    /// A reader that yields at most `limit` bytes of this one.
    fn take(self, limit: u64) -> Take<Self>
    where
        Self: Sized,
    {
        Take { inner: self, limit }
    }

    /// Reads an unsigned byte.
    fn read_u8(&mut self) -> ReadNum<'_, Self, 1, u8>
    where
        Self: Unpin,
    {
        ReadNum::new(self, |b| b[0])
    }

    /// Reads a signed byte.
    fn read_i8(&mut self) -> ReadNum<'_, Self, 1, i8>
    where
        Self: Unpin,
    {
        ReadNum::new(self, i8::from_be_bytes)
    }

    /// Reads a big-endian `u16`.
    fn read_u16(&mut self) -> ReadNum<'_, Self, 2, u16>
    where
        Self: Unpin,
    {
        ReadNum::new(self, u16::from_be_bytes)
    }

    /// Reads a big-endian `u32`.
    fn read_u32(&mut self) -> ReadNum<'_, Self, 4, u32>
    where
        Self: Unpin,
    {
        ReadNum::new(self, u32::from_be_bytes)
    }

    /// Reads a big-endian `i32`.
    fn read_i32(&mut self) -> ReadNum<'_, Self, 4, i32>
    where
        Self: Unpin,
    {
        ReadNum::new(self, i32::from_be_bytes)
    }

    /// Reads a big-endian `u64`.
    fn read_u64(&mut self) -> ReadNum<'_, Self, 8, u64>
    where
        Self: Unpin,
    {
        ReadNum::new(self, u64::from_be_bytes)
    }

    /// Reads a big-endian `i64`.
    fn read_i64(&mut self) -> ReadNum<'_, Self, 8, i64>
    where
        Self: Unpin,
    {
        ReadNum::new(self, i64::from_be_bytes)
    }

    /// Reads a little-endian `u16`.
    fn read_u16_le(&mut self) -> ReadNum<'_, Self, 2, u16>
    where
        Self: Unpin,
    {
        ReadNum::new(self, u16::from_le_bytes)
    }

    /// Reads a little-endian `u32`.
    fn read_u32_le(&mut self) -> ReadNum<'_, Self, 4, u32>
    where
        Self: Unpin,
    {
        ReadNum::new(self, u32::from_le_bytes)
    }

    /// Reads a little-endian `u64`.
    fn read_u64_le(&mut self) -> ReadNum<'_, Self, 8, u64>
    where
        Self: Unpin,
    {
        ReadNum::new(self, u64::from_le_bytes)
    }
}

impl<R: AsyncRead + ?Sized> AsyncReadExt for R {}

/// Future of [`AsyncReadExt::read`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct Read<'a, R: ?Sized> {
    reader: &'a mut R,
    buf: &'a mut [u8],
}

impl<R: AsyncRead + Unpin + ?Sized> Future for Read<'_, R> {
    type Output = io::Result<usize>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut buf = ReadBuf::new(this.buf);
        ready!(Pin::new(&mut *this.reader).poll_read(cx, &mut buf))?;
        Poll::Ready(Ok(buf.filled().len()))
    }
}

/// Future of [`AsyncReadExt::read_exact`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct ReadExact<'a, R: ?Sized> {
    reader: &'a mut R,
    buf: &'a mut [u8],
    filled: usize,
}

fn poll_read_exact<R: AsyncRead + Unpin + ?Sized>(
    reader: &mut R,
    buf: &mut [u8],
    filled: &mut usize,
    cx: &mut Context<'_>,
) -> Poll<io::Result<()>> {
    while *filled < buf.len() {
        let mut read_buf = ReadBuf::new(&mut buf[*filled..]);
        ready!(Pin::new(&mut *reader).poll_read(cx, &mut read_buf))?;
        let n = read_buf.filled().len();
        if n == 0 {
            return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
        }
        *filled += n;
    }
    Poll::Ready(Ok(()))
}

impl<R: AsyncRead + Unpin + ?Sized> Future for ReadExact<'_, R> {
    type Output = io::Result<usize>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        ready!(poll_read_exact(this.reader, this.buf, &mut this.filled, cx))?;
        Poll::Ready(Ok(this.filled))
    }
}

/// Future of the fixed-size number reads of [`AsyncReadExt`].
#[must_use = "futures do nothing unless awaited"]
pub struct ReadNum<'a, R: ?Sized, const N: usize, T> {
    reader: &'a mut R,
    buf: [u8; N],
    filled: usize,
    convert: fn([u8; N]) -> T,
    _marker: PhantomData<fn() -> T>,
}

impl<'a, R: ?Sized, const N: usize, T> ReadNum<'a, R, N, T> {
    fn new(reader: &'a mut R, convert: fn([u8; N]) -> T) -> Self {
        Self {
            reader,
            buf: [0; N],
            filled: 0,
            convert,
            _marker: PhantomData,
        }
    }
}

impl<R: AsyncRead + Unpin + ?Sized, const N: usize, T> Future for ReadNum<'_, R, N, T> {
    type Output = io::Result<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        ready!(poll_read_exact(
            this.reader,
            &mut this.buf,
            &mut this.filled,
            cx
        ))?;
        Poll::Ready(Ok((this.convert)(this.buf)))
    }
}

/// Future of [`AsyncReadExt::read_to_end`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct ReadToEnd<'a, R: ?Sized> {
    reader: &'a mut R,
    buf: &'a mut Vec<u8>,
    start: usize,
}

fn poll_read_to_end<R: AsyncRead + Unpin + ?Sized>(
    reader: &mut R,
    buf: &mut Vec<u8>,
    cx: &mut Context<'_>,
) -> Poll<io::Result<()>> {
    loop {
        if buf.capacity() - buf.len() < 32 {
            buf.reserve(buf.capacity().max(64));
        }
        let len = buf.len();
        let spare = buf.spare_capacity_mut();
        let mut read_buf = ReadBuf::uninit(spare);
        let poll = Pin::new(&mut *reader).poll_read(cx, &mut read_buf);
        let n = read_buf.filled().len();
        // SAFETY: `ReadBuf` filled (and so initialized) `n` bytes of the spare capacity.
        unsafe { buf.set_len(len + n) };
        match poll {
            Poll::Pending => return Poll::Pending,
            Poll::Ready(Err(e)) => return Poll::Ready(Err(e)),
            Poll::Ready(Ok(())) if n == 0 => return Poll::Ready(Ok(())),
            Poll::Ready(Ok(())) => {}
        }
    }
}

impl<R: AsyncRead + Unpin + ?Sized> Future for ReadToEnd<'_, R> {
    type Output = io::Result<usize>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        ready!(poll_read_to_end(this.reader, this.buf, cx))?;
        Poll::Ready(Ok(this.buf.len() - this.start))
    }
}

/// Future of [`AsyncReadExt::read_to_string`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct ReadToString<'a, R: ?Sized> {
    reader: &'a mut R,
    bytes: Vec<u8>,
    out: &'a mut String,
    start: usize,
}

/// Moves `bytes` into `out` if they are UTF-8; otherwise restores the first `start` bytes.
fn finish_text(
    out: &mut String,
    bytes: Vec<u8>,
    start: usize,
    result: io::Result<usize>,
) -> io::Result<usize> {
    match String::from_utf8(bytes) {
        Ok(text) => {
            *out = text;
            result
        }
        Err(e) => {
            let mut bytes = e.into_bytes();
            bytes.truncate(start);
            *out = String::from_utf8(bytes).unwrap_or_default();
            result.and_then(|_| {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "stream did not contain valid UTF-8",
                ))
            })
        }
    }
}

impl<R: AsyncRead + Unpin + ?Sized> Future for ReadToString<'_, R> {
    type Output = io::Result<usize>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let result = ready!(poll_read_to_end(this.reader, &mut this.bytes, cx));
        let bytes = mem::take(&mut this.bytes);
        let read = bytes.len() - this.start;
        Poll::Ready(finish_text(
            this.out,
            bytes,
            this.start,
            result.map(|()| read),
        ))
    }
}

/// Reader of [`AsyncReadExt::take`].
#[derive(Debug)]
pub struct Take<R> {
    inner: R,
    limit: u64,
}

impl<R> Take<R> {
    /// How many bytes may still be read.
    #[must_use]
    pub const fn limit(&self) -> u64 {
        self.limit
    }

    /// Sets how many bytes may still be read.
    pub const fn set_limit(&mut self, limit: u64) {
        self.limit = limit;
    }

    /// The wrapped reader.
    #[must_use]
    pub fn into_inner(self) -> R {
        self.inner
    }

    /// The wrapped reader.
    #[must_use]
    pub const fn get_ref(&self) -> &R {
        &self.inner
    }

    /// The wrapped reader.
    pub const fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for Take<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.limit == 0 {
            return Poll::Ready(Ok(()));
        }
        let max = usize::try_from(this.limit).unwrap_or(usize::MAX);
        let mut inner = buf.take(max);
        ready!(Pin::new(&mut this.inner).poll_read(cx, &mut inner))?;
        let n = inner.filled().len();
        // SAFETY: the inner reader initialized and filled `n` bytes of `buf`'s unfilled part.
        unsafe { buf.assume_init(n) };
        buf.advance(n);
        this.limit -= n as u64;
        Poll::Ready(Ok(()))
    }
}

/// Helpers for [`AsyncWrite`].
pub trait AsyncWriteExt: AsyncWrite {
    /// Writes some of `buf`, returning how many bytes were written.
    fn write<'a>(&'a mut self, buf: &'a [u8]) -> Write<'a, Self>
    where
        Self: Unpin,
    {
        Write { writer: self, buf }
    }

    /// Writes from several buffers, returning how many bytes were written.
    fn write_vectored<'a, 'b>(&'a mut self, bufs: &'a [IoSlice<'b>]) -> WriteVectored<'a, 'b, Self>
    where
        Self: Unpin,
    {
        WriteVectored { writer: self, bufs }
    }

    /// Writes all of `buf`.
    fn write_all<'a>(&'a mut self, buf: &'a [u8]) -> WriteAll<'a, Self>
    where
        Self: Unpin,
    {
        WriteAll { writer: self, buf }
    }

    /// Flushes buffered data.
    fn flush(&mut self) -> Flush<'_, Self>
    where
        Self: Unpin,
    {
        Flush { writer: self }
    }

    /// Shuts down the writing side.
    fn shutdown(&mut self) -> Shutdown<'_, Self>
    where
        Self: Unpin,
    {
        Shutdown { writer: self }
    }

    /// Writes an unsigned byte.
    fn write_u8(&mut self, n: u8) -> WriteNum<'_, Self, 1>
    where
        Self: Unpin,
    {
        WriteNum::new(self, [n])
    }

    /// Writes a big-endian `u16`.
    fn write_u16(&mut self, n: u16) -> WriteNum<'_, Self, 2>
    where
        Self: Unpin,
    {
        WriteNum::new(self, n.to_be_bytes())
    }

    /// Writes a big-endian `u32`.
    fn write_u32(&mut self, n: u32) -> WriteNum<'_, Self, 4>
    where
        Self: Unpin,
    {
        WriteNum::new(self, n.to_be_bytes())
    }

    /// Writes a big-endian `u64`.
    fn write_u64(&mut self, n: u64) -> WriteNum<'_, Self, 8>
    where
        Self: Unpin,
    {
        WriteNum::new(self, n.to_be_bytes())
    }

    /// Writes a little-endian `u32`.
    fn write_u32_le(&mut self, n: u32) -> WriteNum<'_, Self, 4>
    where
        Self: Unpin,
    {
        WriteNum::new(self, n.to_le_bytes())
    }

    /// Writes a little-endian `u64`.
    fn write_u64_le(&mut self, n: u64) -> WriteNum<'_, Self, 8>
    where
        Self: Unpin,
    {
        WriteNum::new(self, n.to_le_bytes())
    }
}

impl<W: AsyncWrite + ?Sized> AsyncWriteExt for W {}

/// Future of [`AsyncWriteExt::write`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct Write<'a, W: ?Sized> {
    writer: &'a mut W,
    buf: &'a [u8],
}

impl<W: AsyncWrite + Unpin + ?Sized> Future for Write<'_, W> {
    type Output = io::Result<usize>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        Pin::new(&mut *this.writer).poll_write(cx, this.buf)
    }
}

/// Future of [`AsyncWriteExt::write_vectored`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct WriteVectored<'a, 'b, W: ?Sized> {
    writer: &'a mut W,
    bufs: &'a [IoSlice<'b>],
}

impl<W: AsyncWrite + Unpin + ?Sized> Future for WriteVectored<'_, '_, W> {
    type Output = io::Result<usize>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        Pin::new(&mut *this.writer).poll_write_vectored(cx, this.bufs)
    }
}

/// Future of [`AsyncWriteExt::write_all`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct WriteAll<'a, W: ?Sized> {
    writer: &'a mut W,
    buf: &'a [u8],
}

fn poll_write_all<W: AsyncWrite + Unpin + ?Sized>(
    writer: &mut W,
    buf: &mut &[u8],
    cx: &mut Context<'_>,
) -> Poll<io::Result<()>> {
    while !buf.is_empty() {
        let n = ready!(Pin::new(&mut *writer).poll_write(cx, buf))?;
        if n == 0 {
            return Poll::Ready(Err(io::ErrorKind::WriteZero.into()));
        }
        *buf = &buf[n..];
    }
    Poll::Ready(Ok(()))
}

impl<W: AsyncWrite + Unpin + ?Sized> Future for WriteAll<'_, W> {
    type Output = io::Result<()>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        poll_write_all(this.writer, &mut this.buf, cx)
    }
}

/// Future of the fixed-size number writes of [`AsyncWriteExt`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct WriteNum<'a, W: ?Sized, const N: usize> {
    writer: &'a mut W,
    buf: [u8; N],
    written: usize,
}

impl<'a, W: ?Sized, const N: usize> WriteNum<'a, W, N> {
    const fn new(writer: &'a mut W, buf: [u8; N]) -> Self {
        Self {
            writer,
            buf,
            written: 0,
        }
    }
}

impl<W: AsyncWrite + Unpin + ?Sized, const N: usize> Future for WriteNum<'_, W, N> {
    type Output = io::Result<()>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut rest = &this.buf[this.written..];
        let before = rest.len();
        let poll = poll_write_all(this.writer, &mut rest, cx);
        this.written += before - rest.len();
        poll
    }
}

/// Future of [`AsyncWriteExt::flush`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct Flush<'a, W: ?Sized> {
    writer: &'a mut W,
}

impl<W: AsyncWrite + Unpin + ?Sized> Future for Flush<'_, W> {
    type Output = io::Result<()>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut *self.get_mut().writer).poll_flush(cx)
    }
}

/// Future of [`AsyncWriteExt::shutdown`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct Shutdown<'a, W: ?Sized> {
    writer: &'a mut W,
}

impl<W: AsyncWrite + Unpin + ?Sized> Future for Shutdown<'_, W> {
    type Output = io::Result<()>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut *self.get_mut().writer).poll_shutdown(cx)
    }
}

/// Helpers for [`AsyncBufRead`].
pub trait AsyncBufReadExt: AsyncBufRead {
    /// Reads until `byte` (included) or end of stream, appending to `buf`.
    fn read_until<'a>(&'a mut self, byte: u8, buf: &'a mut Vec<u8>) -> ReadUntil<'a, Self>
    where
        Self: Unpin,
    {
        ReadUntil {
            reader: self,
            byte,
            buf,
            read: 0,
        }
    }

    /// Reads a line (with its `\n`) into `buf`, returning how many bytes were read.
    fn read_line<'a>(&'a mut self, buf: &'a mut String) -> ReadLine<'a, Self>
    where
        Self: Unpin,
    {
        let start = buf.len();
        ReadLine {
            reader: self,
            bytes: mem::take(buf).into_bytes(),
            out: buf,
            read: 0,
            start,
        }
    }

    /// The lines of this reader, without their line endings.
    fn lines(self) -> Lines<Self>
    where
        Self: Sized,
    {
        Lines {
            reader: self,
            buf: Vec::new(),
            read: 0,
        }
    }

    /// The internal buffer, filled if it was empty.
    fn fill_buf(&mut self) -> FillBuf<'_, Self>
    where
        Self: Unpin,
    {
        FillBuf { reader: Some(self) }
    }

    /// Marks `amt` bytes of the internal buffer as consumed.
    fn consume(&mut self, amt: usize)
    where
        Self: Unpin,
    {
        Pin::new(self).consume(amt);
    }
}

impl<R: AsyncBufRead + ?Sized> AsyncBufReadExt for R {}

fn poll_read_until<R: AsyncBufRead + Unpin + ?Sized>(
    reader: &mut R,
    byte: u8,
    buf: &mut Vec<u8>,
    read: &mut usize,
    cx: &mut Context<'_>,
) -> Poll<io::Result<usize>> {
    loop {
        let (done, used) = {
            let available = ready!(Pin::new(&mut *reader).poll_fill_buf(cx))?;
            if let Some(i) = available.iter().position(|b| *b == byte) {
                buf.extend_from_slice(&available[..=i]);
                (true, i + 1)
            } else {
                buf.extend_from_slice(available);
                (available.is_empty(), available.len())
            }
        };
        Pin::new(&mut *reader).consume(used);
        *read += used;
        if done {
            return Poll::Ready(Ok(mem::replace(read, 0)));
        }
    }
}

/// Future of [`AsyncBufReadExt::read_until`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct ReadUntil<'a, R: ?Sized> {
    reader: &'a mut R,
    byte: u8,
    buf: &'a mut Vec<u8>,
    read: usize,
}

impl<R: AsyncBufRead + Unpin + ?Sized> Future for ReadUntil<'_, R> {
    type Output = io::Result<usize>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        poll_read_until(this.reader, this.byte, this.buf, &mut this.read, cx)
    }
}

/// Future of [`AsyncBufReadExt::read_line`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct ReadLine<'a, R: ?Sized> {
    reader: &'a mut R,
    bytes: Vec<u8>,
    out: &'a mut String,
    read: usize,
    start: usize,
}

impl<R: AsyncBufRead + Unpin + ?Sized> Future for ReadLine<'_, R> {
    type Output = io::Result<usize>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let result = ready!(poll_read_until(
            this.reader,
            b'\n',
            &mut this.bytes,
            &mut this.read,
            cx
        ));
        let bytes = mem::take(&mut this.bytes);
        Poll::Ready(finish_text(this.out, bytes, this.start, result))
    }
}

/// Future of [`AsyncBufReadExt::fill_buf`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct FillBuf<'a, R: ?Sized> {
    reader: Option<&'a mut R>,
}

impl<'a, R: AsyncBufRead + Unpin + ?Sized> Future for FillBuf<'a, R> {
    type Output = io::Result<&'a [u8]>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let reader = this.reader.take().expect("FillBuf polled after completion");
        match Pin::new(&mut *reader).poll_fill_buf(cx) {
            Poll::Ready(Ok(slice)) => {
                // SAFETY: `slice` borrows from `*reader`, which lives for `'a` and is not used
                // again by this future; this only widens the reborrow's lifetime to `'a`.
                let slice: &'a [u8] = unsafe { &*std::ptr::from_ref::<[u8]>(slice) };
                Poll::Ready(Ok(slice))
            }
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Pending => {
                this.reader = Some(reader);
                Poll::Pending
            }
        }
    }
}

/// The lines of a reader ([`AsyncBufReadExt::lines`]).
#[derive(Debug)]
pub struct Lines<R> {
    reader: R,
    buf: Vec<u8>,
    read: usize,
}

impl<R: AsyncBufRead + Unpin> Lines<R> {
    /// The next line, without its line ending, or `None` at end of stream.
    ///
    /// # Errors
    ///
    /// * The underlying I/O error, or invalid UTF-8
    pub async fn next_line(&mut self) -> io::Result<Option<String>> {
        std::future::poll_fn(|cx| Pin::new(&mut *self).poll_next_line(cx)).await
    }

    /// Polls for the next line.
    ///
    /// # Errors
    ///
    /// * The underlying I/O error, or invalid UTF-8
    pub fn poll_next_line(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<io::Result<Option<String>>> {
        let this = self.get_mut();
        let n = ready!(poll_read_until(
            &mut this.reader,
            b'\n',
            &mut this.buf,
            &mut this.read,
            cx
        ))?;
        if n == 0 && this.buf.is_empty() {
            return Poll::Ready(Ok(None));
        }
        let mut bytes = mem::take(&mut this.buf);
        if bytes.last() == Some(&b'\n') {
            bytes.pop();
            if bytes.last() == Some(&b'\r') {
                bytes.pop();
            }
        }
        Poll::Ready(String::from_utf8(bytes).map(Some).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "stream did not contain valid UTF-8",
            )
        }))
    }

    /// The wrapped reader.
    #[must_use]
    pub fn into_inner(self) -> R {
        self.reader
    }

    /// The wrapped reader.
    pub const fn get_mut(&mut self) -> &mut R {
        &mut self.reader
    }
}

/// Helpers for [`AsyncSeek`].
pub trait AsyncSeekExt: AsyncSeek {
    /// Seeks to `position`, returning the new position.
    fn seek(&mut self, position: SeekFrom) -> Seek<'_, Self>
    where
        Self: Unpin,
    {
        Seek {
            seeker: self,
            position: Some(position),
        }
    }

    /// Seeks to the start.
    fn rewind(&mut self) -> Seek<'_, Self>
    where
        Self: Unpin,
    {
        self.seek(SeekFrom::Start(0))
    }

    /// The current position.
    fn stream_position(&mut self) -> Seek<'_, Self>
    where
        Self: Unpin,
    {
        self.seek(SeekFrom::Current(0))
    }
}

impl<S: AsyncSeek + ?Sized> AsyncSeekExt for S {}

/// Future of [`AsyncSeekExt::seek`].
#[derive(Debug)]
#[must_use = "futures do nothing unless awaited"]
pub struct Seek<'a, S: ?Sized> {
    seeker: &'a mut S,
    position: Option<SeekFrom>,
}

impl<S: AsyncSeek + Unpin + ?Sized> Future for Seek<'_, S> {
    type Output = io::Result<u64>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        if let Some(position) = this.position {
            // Finish any seek in progress before starting ours.
            ready!(Pin::new(&mut *this.seeker).poll_complete(cx))?;
            Pin::new(&mut *this.seeker).start_seek(position)?;
            this.position = None;
        }
        Pin::new(&mut *this.seeker).poll_complete(cx)
    }
}
