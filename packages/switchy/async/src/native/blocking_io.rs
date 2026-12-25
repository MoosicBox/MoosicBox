//! Asynchronous I/O over a blocking reader or writer, run on the blocking pool: the process's
//! standard streams, and (on Windows) a child's anonymous pipes.
//!
//! A read with nothing buffered starts one blocking read of up to 8 KiB; its bytes are handed
//! out from a buffer. A write copies the bytes and starts one blocking `write_all`, reporting
//! them written at once; the next write (or a flush) waits for it and reports its error.

use std::{
    fmt,
    io::{self, Read, Write},
    pin::Pin,
    task::{Context, Poll, ready},
};

use super::task::{JoinHandle, spawn_blocking};
use crate::shared::io::{AsyncRead, AsyncWrite, ReadBuf};

const CHUNK: usize = 8 * 1024;

enum State<T> {
    Idle(Option<T>),
    Busy(JoinHandle<(io::Result<usize>, Vec<u8>, T)>),
}

/// `T`'s blocking reads and writes, made asynchronous by the blocking pool.
pub struct Blocking<T> {
    state: State<T>,
    buf: Vec<u8>,
    pos: usize,
}

impl<T> fmt::Debug for Blocking<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Blocking").finish_non_exhaustive()
    }
}

// `T` is never pinned: it moves to and from the blocking pool.
impl<T> Unpin for Blocking<T> {}

impl<T> Blocking<T> {
    pub const fn new(inner: T) -> Self {
        Self {
            state: State::Idle(Some(inner)),
            buf: Vec::new(),
            pos: 0,
        }
    }
}

#[cfg(all(windows, feature = "process"))]
impl<T> Blocking<T> {
    /// The value itself.
    ///
    /// # Errors
    ///
    /// * If an operation is still in flight, which has the value
    pub fn into_inner(self) -> io::Result<T> {
        match self.state {
            State::Idle(Some(inner)) => Ok(inner),
            State::Idle(None) | State::Busy(_) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "a read or write of the pipe is still under way",
            )),
        }
    }

    /// Whether bytes were read that nobody took yet.
    pub const fn has_unread(&self) -> bool {
        self.pos < self.buf.len()
    }
}

impl<T: Send + 'static> Blocking<T> {
    /// Waits for the operation in flight, keeping its buffer; returns its result.
    fn poll_busy(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<usize>> {
        let State::Busy(handle) = &mut self.state else {
            return Poll::Ready(Ok(0));
        };
        let (result, buf, inner) = ready!(Pin::new(handle).poll(cx)).map_err(io::Error::from)?;
        self.buf = buf;
        self.state = State::Idle(Some(inner));
        Poll::Ready(result)
    }

    fn take_inner(&mut self) -> T {
        let State::Idle(inner) = &mut self.state else {
            unreachable!("idle when taken")
        };
        inner.take().expect("the inner value is home while idle")
    }
}

impl<T: Read + Send + 'static> AsyncRead for Blocking<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        dst: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = &mut *self;
        loop {
            if this.pos < this.buf.len() {
                let n = (this.buf.len() - this.pos).min(dst.remaining());
                dst.put_slice(&this.buf[this.pos..this.pos + n]);
                this.pos += n;
                return Poll::Ready(Ok(()));
            }
            if matches!(this.state, State::Busy(_)) {
                let n = ready!(this.poll_busy(cx))?;
                this.buf.truncate(n);
                this.pos = 0;
                if n == 0 {
                    return Poll::Ready(Ok(()));
                }
                continue;
            }
            let mut inner = this.take_inner();
            let mut buf = std::mem::take(&mut this.buf);
            buf.resize(CHUNK.min(dst.remaining().max(1)), 0);
            this.state = State::Busy(spawn_blocking(move || {
                let result = inner.read(&mut buf);
                (result, buf, inner)
            }));
        }
    }
}

impl<T: Write + Send + 'static> AsyncWrite for Blocking<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        src: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = &mut *self;
        if matches!(this.state, State::Busy(_)) {
            ready!(this.poll_busy(cx))?;
        }
        let mut inner = this.take_inner();
        let mut buf = std::mem::take(&mut this.buf);
        buf.clear();
        buf.extend_from_slice(src);
        this.state = State::Busy(spawn_blocking(move || {
            let result = inner
                .write_all(&buf)
                .and_then(|()| inner.flush())
                .map(|()| buf.len());
            (result, buf, inner)
        }));
        Poll::Ready(Ok(src.len()))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        ready!(self.poll_busy(cx))?;
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_flush(cx)
    }
}

/// The process's standard input ([`stdin`]).
#[derive(Debug)]
pub struct Stdin(Blocking<io::Stdin>);

/// The process's standard output ([`stdout`]).
#[derive(Debug)]
pub struct Stdout(Blocking<io::Stdout>);

/// The process's standard error ([`stderr`]).
#[derive(Debug)]
pub struct Stderr(Blocking<io::Stderr>);

/// The process's standard input, read on the blocking pool.
///
/// A read in flight keeps a blocking thread (and, at shutdown, the runtime) waiting for input.
#[must_use]
pub fn stdin() -> Stdin {
    Stdin(Blocking::new(io::stdin()))
}

/// The process's standard output, written on the blocking pool.
#[must_use]
pub fn stdout() -> Stdout {
    Stdout(Blocking::new(io::stdout()))
}

/// The process's standard error, written on the blocking pool.
#[must_use]
pub fn stderr() -> Stderr {
    Stderr(Blocking::new(io::stderr()))
}

impl AsyncRead for Stdin {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_read(cx, buf)
    }
}

macro_rules! std_writer {
    ($ty:ty) => {
        impl AsyncWrite for $ty {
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
    };
}

std_writer!(Stdout);
std_writer!(Stderr);
