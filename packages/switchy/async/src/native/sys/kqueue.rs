//! `kqueue` (macOS and the BSDs).

use std::{
    io,
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    ptr,
    time::Duration,
};

use super::{Event, Interest, WAKE_TOKEN};

/// A `kqueue` with a user event to wake it.
#[derive(Debug)]
pub struct Poller {
    kq: OwnedFd,
}

const MAX_EVENTS: usize = 256;

const fn kevent(ident: usize, filter: i16, flags: u16, note: u32, udata: u64) -> libc::kevent {
    // SAFETY: `kevent` is plain old data; all-zero is a valid value.
    let mut ev: libc::kevent = unsafe { std::mem::zeroed() };
    ev.ident = ident as _;
    ev.filter = filter as _;
    ev.flags = flags as _;
    ev.fflags = note as _;
    ev.udata = udata as _;
    ev
}

impl Poller {
    pub fn new() -> io::Result<Self> {
        // SAFETY: plain syscall.
        let fd = unsafe { libc::kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fd` is a new descriptor we own.
        let kq = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: plain syscall on our descriptor.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(io::Error::last_os_error());
        }
        let poller = Self { kq };
        poller.apply(&mut [kevent(
            0,
            libc::EVFILT_USER,
            libc::EV_ADD | libc::EV_CLEAR | libc::EV_RECEIPT,
            0,
            WAKE_TOKEN,
        )])?;
        Ok(poller)
    }

    /// Applies `changes`, reporting the first error (`EV_RECEIPT` makes each change report one).
    fn apply(&self, changes: &mut [libc::kevent]) -> io::Result<()> {
        if changes.is_empty() {
            return Ok(());
        }
        let len = i32::try_from(changes.len()).expect("few changes");
        // SAFETY: the change list doubles as the receipt list, of the same length.
        let n = unsafe {
            libc::kevent(
                self.kq.as_raw_fd(),
                changes.as_ptr(),
                len,
                changes.as_mut_ptr(),
                len,
                ptr::null(),
            )
        };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        for ev in &changes[..usize::try_from(n).unwrap_or(0)] {
            if (ev.flags & libc::EV_ERROR) != 0 && ev.data != 0 {
                let errno = i32::try_from(ev.data).unwrap_or(libc::EINVAL);
                // Deleting a filter that was never added is not an error for us; neither is
                // registering a pipe's write end for reading on systems that refuse it.
                if errno != libc::ENOENT && errno != libc::EPIPE {
                    return Err(io::Error::from_raw_os_error(errno));
                }
            }
        }
        Ok(())
    }

    pub fn register(&self, fd: RawFd, token: u64, interest: Interest) -> io::Result<()> {
        let ident = usize::try_from(fd).map_err(|_| io::ErrorKind::InvalidInput)?;
        let flags = libc::EV_ADD | libc::EV_CLEAR | libc::EV_RECEIPT;
        let mut changes = Vec::with_capacity(2);
        if interest.readable {
            changes.push(kevent(ident, libc::EVFILT_READ, flags, 0, token));
        }
        if interest.writable {
            changes.push(kevent(ident, libc::EVFILT_WRITE, flags, 0, token));
        }
        self.apply(&mut changes)
    }

    pub fn deregister(&self, fd: RawFd, interest: Interest) -> io::Result<()> {
        let ident = usize::try_from(fd).map_err(|_| io::ErrorKind::InvalidInput)?;
        let flags = libc::EV_DELETE | libc::EV_RECEIPT;
        let mut changes = Vec::with_capacity(2);
        if interest.readable {
            changes.push(kevent(ident, libc::EVFILT_READ, flags, 0, 0));
        }
        if interest.writable {
            changes.push(kevent(ident, libc::EVFILT_WRITE, flags, 0, 0));
        }
        self.apply(&mut changes)
    }

    /// Reports `pid`'s exit as a readable event under `token` (one shot).
    #[cfg(feature = "process")]
    pub fn register_process(&self, pid: u32, token: u64) -> io::Result<()> {
        let ident = usize::try_from(pid).map_err(|_| io::ErrorKind::InvalidInput)?;
        self.apply(&mut [kevent(
            ident,
            libc::EVFILT_PROC,
            libc::EV_ADD | libc::EV_ONESHOT | libc::EV_RECEIPT,
            libc::NOTE_EXIT,
            token,
        )])
    }

    #[cfg(feature = "process")]
    pub fn deregister_process(&self, pid: u32) {
        let Ok(ident) = usize::try_from(pid) else {
            return;
        };
        // A process that exited already removed its one-shot event; ignore that.
        let _ = self.apply(&mut [kevent(
            ident,
            libc::EVFILT_PROC,
            libc::EV_DELETE | libc::EV_RECEIPT,
            0,
            0,
        )]);
    }

    /// Waits for events (at most `timeout`; `None` waits indefinitely) and appends them.
    pub fn poll(&self, events: &mut Vec<Event>, timeout: Option<Duration>) -> io::Result<()> {
        // SAFETY: `kevent` is plain old data.
        let mut raw: [libc::kevent; MAX_EVENTS] = unsafe { std::mem::zeroed() };
        let ts = timeout.map(|t| libc::timespec {
            tv_sec: libc::time_t::try_from(t.as_secs()).unwrap_or(libc::time_t::MAX),
            tv_nsec: libc::c_long::from(t.subsec_nanos()),
        });
        let ts_ptr = ts.as_ref().map_or(ptr::null(), ptr::from_ref);
        // SAFETY: `raw` has room for `MAX_EVENTS` events; no changes are passed.
        let n = unsafe {
            libc::kevent(
                self.kq.as_raw_fd(),
                ptr::null(),
                0,
                raw.as_mut_ptr(),
                i32::try_from(MAX_EVENTS).unwrap_or(i32::MAX),
                ts_ptr,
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
            let token = ev.udata as u64;
            let mut event = Event {
                token,
                ..Event::default()
            };
            let eof = (ev.flags & libc::EV_EOF) != 0;
            let error = (ev.flags & libc::EV_ERROR) != 0 || (eof && ev.fflags != 0);
            match ev.filter {
                libc::EVFILT_READ => {
                    event.readable = true;
                    event.read_closed = eof;
                }
                libc::EVFILT_WRITE => {
                    event.writable = true;
                    event.write_closed = eof;
                }
                libc::EVFILT_PROC => {
                    event.readable = true;
                    event.read_closed = true;
                }
                libc::EVFILT_USER => {}
                _ => continue,
            }
            if error {
                event.error = true;
                event.readable = true;
                event.writable = true;
            }
            events.push(event);
        }
        Ok(())
    }

    /// Wakes a thread blocked in [`Self::poll`] (or the next one to call it).
    pub fn wake(&self) -> io::Result<()> {
        self.apply(&mut [kevent(
            0,
            libc::EVFILT_USER,
            libc::EV_RECEIPT,
            libc::NOTE_TRIGGER,
            WAKE_TOKEN,
        )])
    }
}
