//! `epoll` (Linux and Android).

use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    time::Duration,
};

use super::{Event, Interest, WAKE_TOKEN};

/// An `epoll` instance with an `eventfd` to wake it.
#[derive(Debug)]
pub struct Poller {
    epoll: OwnedFd,
    wake: OwnedFd,
}

const MAX_EVENTS: usize = 256;

/// An epoll flag as the event mask bits.
const fn bits(flag: libc::c_int) -> u32 {
    flag.cast_unsigned()
}

fn check(ret: libc::c_int) -> io::Result<libc::c_int> {
    if ret < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(ret)
    }
}

impl Poller {
    pub fn new() -> io::Result<Self> {
        // SAFETY: plain syscalls; the descriptors are new and owned here.
        let epoll =
            unsafe { OwnedFd::from_raw_fd(check(libc::epoll_create1(libc::EPOLL_CLOEXEC))?) };
        // SAFETY: as above.
        let wake = unsafe {
            OwnedFd::from_raw_fd(check(libc::eventfd(
                0,
                libc::EFD_CLOEXEC | libc::EFD_NONBLOCK,
            ))?)
        };
        let poller = Self { epoll, wake };
        poller.ctl(
            libc::EPOLL_CTL_ADD,
            poller.wake.as_raw_fd(),
            bits(libc::EPOLLIN | libc::EPOLLET),
            WAKE_TOKEN,
        )?;
        Ok(poller)
    }

    fn ctl(&self, op: libc::c_int, fd: RawFd, events: u32, token: u64) -> io::Result<()> {
        let mut ev = libc::epoll_event { events, u64: token };
        // SAFETY: `ev` is a valid event for the call's duration.
        check(unsafe { libc::epoll_ctl(self.epoll.as_raw_fd(), op, fd, &raw mut ev) })?;
        Ok(())
    }

    pub fn register(&self, fd: RawFd, token: u64, interest: Interest) -> io::Result<()> {
        let mut events = bits(libc::EPOLLET);
        if interest.readable {
            events |= bits(libc::EPOLLIN | libc::EPOLLRDHUP);
        }
        if interest.writable {
            events |= bits(libc::EPOLLOUT);
        }
        self.ctl(libc::EPOLL_CTL_ADD, fd, events, token)
    }

    pub fn deregister(&self, fd: RawFd, _interest: Interest) -> io::Result<()> {
        match self.ctl(libc::EPOLL_CTL_DEL, fd, 0, 0) {
            Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(()),
            other => other,
        }
    }

    /// Waits for events (at most `timeout`; `None` waits indefinitely) and appends them.
    pub fn poll(&self, events: &mut Vec<Event>, timeout: Option<Duration>) -> io::Result<()> {
        // SAFETY: `epoll_event` is plain old data.
        let mut raw: [libc::epoll_event; MAX_EVENTS] = unsafe { std::mem::zeroed() };
        let timeout_ms = timeout.map_or(-1, |t| {
            // Round up, so a short timeout does not become a busy zero-timeout loop.
            let ms = t.as_millis() + u128::from(t.subsec_nanos() % 1_000_000 != 0);
            i32::try_from(ms).unwrap_or(i32::MAX)
        });
        // SAFETY: `raw` has room for `MAX_EVENTS` events.
        let n = unsafe {
            libc::epoll_wait(
                self.epoll.as_raw_fd(),
                raw.as_mut_ptr(),
                i32::try_from(MAX_EVENTS).unwrap_or(i32::MAX),
                timeout_ms,
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                return Ok(());
            }
            return Err(err);
        }
        for ev in &raw[..usize::try_from(n).unwrap_or(0)] {
            let token = ev.u64;
            if token == WAKE_TOKEN {
                let mut buf = [0_u8; 8];
                // SAFETY: reads 8 bytes into `buf` from our eventfd; failure (empty) is fine.
                let _ = unsafe {
                    libc::read(self.wake.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len())
                };
                events.push(Event {
                    token,
                    ..Event::default()
                });
                continue;
            }
            let mask = ev.events;
            let error = mask & bits(libc::EPOLLERR) != 0;
            let hup = mask & bits(libc::EPOLLHUP) != 0;
            let rdhup = mask & bits(libc::EPOLLRDHUP) != 0;
            events.push(Event {
                token,
                readable: mask & bits(libc::EPOLLIN | libc::EPOLLPRI) != 0 || rdhup || hup || error,
                writable: mask & bits(libc::EPOLLOUT) != 0 || hup || error,
                read_closed: rdhup || hup,
                write_closed: hup,
                error,
            });
        }
        Ok(())
    }

    /// Wakes a thread blocked in [`Self::poll`] (or the next one to call it).
    pub fn wake(&self) -> io::Result<()> {
        let one: u64 = 1;
        // SAFETY: writes 8 bytes from `one` to our eventfd.
        let n = unsafe {
            libc::write(
                self.wake.as_raw_fd(),
                std::ptr::from_ref(&one).cast(),
                std::mem::size_of::<u64>(),
            )
        };
        if n < 0 {
            let err = io::Error::last_os_error();
            // A full counter already wakes the poller.
            if err.kind() != io::ErrorKind::WouldBlock {
                return Err(err);
            }
        }
        Ok(())
    }
}
