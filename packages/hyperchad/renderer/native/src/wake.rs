//! Wakes a platform toolkit's frame thread from any thread without calling into
//! the platform.
//!
//! The toolkit watches the pipe's read end (on Android, a `Looper`'s
//! `MessageQueue.addOnFileDescriptorEventListener`; on iOS, a dispatch read
//! source); writing a byte wakes it to run a frame. Wakes coalesce: the reader
//! drains every pending byte at once.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;

/// Both ends of a nonblocking wake pipe.
pub struct WakePipe {
    read: OwnedFd,
    write: Arc<OwnedFd>,
}

impl WakePipe {
    /// A new pipe whose ends never block.
    ///
    /// # Errors
    ///
    /// * If the operating system cannot create the pipe
    pub fn new() -> std::io::Result<Self> {
        let mut fds = [0; 2];
        // SAFETY: `fds` has room for the two descriptors `pipe` writes.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        for fd in fds {
            // SAFETY: `fd` was just returned by `pipe` and is open.
            unsafe {
                let flags = libc::fcntl(fd, libc::F_GETFL);
                libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK);
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
        }
        // SAFETY: both descriptors are open and owned by nothing else.
        let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
        Ok(Self {
            read,
            write: Arc::new(write),
        })
    }

    /// The end the toolkit watches.
    #[must_use]
    pub fn read_fd(&self) -> RawFd {
        self.read.as_raw_fd()
    }

    /// A wake callback for any thread.
    #[must_use]
    pub fn waker(&self) -> Arc<dyn Fn() + Send + Sync> {
        let write = self.write.clone();
        Arc::new(move || {
            let byte = 1u8;
            // SAFETY: writes one byte from a live buffer to an open descriptor. A
            // full pipe already holds a pending wake, so a failed write is fine.
            unsafe {
                libc::write(write.as_raw_fd(), std::ptr::from_ref(&byte).cast(), 1);
            }
        })
    }

    /// Discards every pending wake, after the toolkit woke.
    pub fn drain(&self) {
        let mut buffer = [0u8; 64];
        // SAFETY: reads into a live buffer of the given length from an open,
        // nonblocking descriptor; stops when it would block.
        while unsafe {
            libc::read(
                self.read.as_raw_fd(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        } > 0
        {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wakes_coalesce_and_drain_empties_the_pipe() {
        let pipe = WakePipe::new().unwrap();
        let wake = pipe.waker();
        for _ in 0..1000 {
            wake();
        }
        pipe.drain();
        let mut byte = 0u8;
        // SAFETY: as in `drain`.
        let read = unsafe { libc::read(pipe.read_fd(), std::ptr::from_mut(&mut byte).cast(), 1) };
        assert_eq!(read, -1, "the pipe is empty and does not block");
    }
}
