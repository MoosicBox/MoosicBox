//! A non-blocking file descriptor registered with the current runtime's driver.

use std::{
    io::{self, Read, Write},
    os::fd::{AsRawFd, RawFd},
    sync::Arc,
    task::{Context, Poll, ready},
};

use super::{
    driver::{Direction, ScheduledIo},
    scheduler::{Shared, current},
    sys::Interest,
};
use crate::shared::io::ReadBuf;

/// A registration of one descriptor: its readiness, and the driver that reports it.
#[derive(Debug)]
pub(crate) struct Registration {
    shared: Arc<Shared>,
    io: Arc<ScheduledIo>,
    fd: RawFd,
    interest: Interest,
}

pub(crate) fn no_runtime() -> io::Error {
    io::Error::other(
        "there is no reactor running, must be called from the context of a native runtime",
    )
}

impl Registration {
    /// Registers `fd` with the current runtime.
    ///
    /// # Errors
    ///
    /// * Outside a runtime, or if the OS refuses the registration
    pub(crate) fn new(fd: RawFd, interest: Interest) -> io::Result<Self> {
        let shared = current().ok_or_else(no_runtime)?;
        let io = shared.driver.register(fd, interest)?;
        Ok(Self {
            shared,
            io,
            fd,
            interest,
        })
    }

    pub(crate) fn poll_ready(
        &self,
        cx: &mut Context<'_>,
        direction: Direction,
    ) -> Poll<io::Result<()>> {
        ready!(self.io.poll_ready(cx, direction))?;
        Poll::Ready(Ok(()))
    }

    /// Runs `op` once the source is ready in `direction`, until it does not report
    /// `WouldBlock` (which clears the readiness it consumed).
    pub(crate) fn poll_io<R>(
        &self,
        cx: &mut Context<'_>,
        direction: Direction,
        mut op: impl FnMut() -> io::Result<R>,
    ) -> Poll<io::Result<R>> {
        loop {
            let event = ready!(self.io.poll_ready(cx, direction))?;
            match op() {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    self.io.clear_readiness(event);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                result => return Poll::Ready(result),
            }
        }
    }

    /// Runs `op` now if the source might be ready, without waiting.
    pub(crate) fn try_io<R>(
        &self,
        direction: Direction,
        op: impl FnOnce() -> io::Result<R>,
    ) -> io::Result<R> {
        let mut cx = Context::from_waker(std::task::Waker::noop());
        let Poll::Ready(event) = self.io.poll_ready(&mut cx, direction) else {
            return Err(io::ErrorKind::WouldBlock.into());
        };
        let event = event?;
        match op() {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                self.io.clear_readiness(event);
                Err(e)
            }
            result => result,
        }
    }

    /// Waits until the source is ready in `direction`.
    pub(crate) async fn ready(&self, direction: Direction) -> io::Result<()> {
        std::future::poll_fn(|cx| self.poll_ready(cx, direction)).await
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.shared
            .driver
            .deregister(self.fd, self.interest, &self.io);
    }
}

/// An I/O object whose descriptor is registered with the driver. The object is dropped (and
/// so closed) after it is deregistered.
#[derive(Debug)]
pub(crate) struct PollEvented<E: AsRawFd> {
    registration: Option<Registration>,
    io: Option<E>,
}

impl<E: AsRawFd> PollEvented<E> {
    /// Registers `io`, which must already be non-blocking.
    ///
    /// # Errors
    ///
    /// * Outside a runtime, or if the OS refuses the registration
    pub(crate) fn new(io: E, interest: Interest) -> io::Result<Self> {
        let registration = Registration::new(io.as_raw_fd(), interest)?;
        Ok(Self {
            registration: Some(registration),
            io: Some(io),
        })
    }

    pub(crate) fn get_ref(&self) -> &E {
        self.io.as_ref().expect("I/O object present until dropped")
    }

    pub(crate) fn registration(&self) -> &Registration {
        self.registration
            .as_ref()
            .expect("registration present until dropped")
    }

    /// Deregisters and returns the I/O object.
    pub(crate) fn into_inner(mut self) -> E {
        drop(self.registration.take());
        self.io.take().expect("I/O object present until dropped")
    }
}

impl<E: AsRawFd> Drop for PollEvented<E> {
    fn drop(&mut self) {
        // Deregister before the descriptor closes.
        drop(self.registration.take());
        drop(self.io.take());
    }
}

impl<E: AsRawFd> PollEvented<E>
where
    for<'a> &'a E: Read + Write,
{
    pub(crate) fn poll_read(
        &self,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let io = self.get_ref();
        let n = ready!(self.registration().poll_io(cx, Direction::Read, || {
            let mut reader = io;
            reader.read(buf.initialize_unfilled())
        }))?;
        buf.advance(n);
        Poll::Ready(Ok(()))
    }

    pub(crate) fn poll_write(&self, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        let io = self.get_ref();
        self.registration().poll_io(cx, Direction::Write, || {
            let mut writer = io;
            writer.write(data)
        })
    }

    pub(crate) fn poll_write_vectored(
        &self,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let io = self.get_ref();
        self.registration().poll_io(cx, Direction::Write, || {
            let mut writer = io;
            writer.write_vectored(bufs)
        })
    }

    pub(crate) fn try_read(&self, buf: &mut [u8]) -> io::Result<usize> {
        let io = self.get_ref();
        self.registration().try_io(Direction::Read, || {
            let mut reader = io;
            reader.read(buf)
        })
    }

    pub(crate) fn try_write(&self, buf: &[u8]) -> io::Result<usize> {
        let io = self.get_ref();
        self.registration().try_io(Direction::Write, || {
            let mut writer = io;
            writer.write(buf)
        })
    }
}

/// Sets `fd` non-blocking (and close-on-exec).
pub(crate) fn set_nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: plain fcntl calls on a descriptor the caller owns.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        if libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd_flags = libc::fcntl(fd, libc::F_GETFD);
        if fd_flags >= 0 {
            libc::fcntl(fd, libc::F_SETFD, fd_flags | libc::FD_CLOEXEC);
        }
    }
    Ok(())
}
