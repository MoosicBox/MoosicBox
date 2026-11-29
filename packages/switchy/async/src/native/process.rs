//! Child processes with asynchronous waiting and piped standard streams.
//!
//! Waiting for a child's exit is a driver event: `EVFILT_PROC` on kqueue systems, a pidfd on
//! Linux, and (where neither is available) a thread blocked in `waitid(WNOWAIT)` that only
//! reports the exit, leaving the reaping to [`Child::wait`]. A child dropped before it was
//! waited for is reaped by a small detached thread (and killed first with
//! [`Command::kill_on_drop`]).

use std::{
    ffi::OsStr,
    fmt,
    fs::File,
    io::{self, IoSlice},
    path::Path,
    pin::Pin,
    process as std_process,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll, Waker},
};

#[cfg(unix)]
use std::os::{
    fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd},
    unix::process::CommandExt,
};

pub use std::process::{ExitStatus, Output, Stdio};

use crate::shared::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};

use super::{
    io_source::{PollEvented, set_nonblocking},
    no_runtime,
    scheduler::{Shared, current},
    sys::Interest,
};

/// A process builder, as `std::process::Command`, whose children are waited for asynchronously.
pub struct Command {
    std: std_process::Command,
    kill_on_drop: bool,
    stdin_set: bool,
    stdout_set: bool,
    stderr_set: bool,
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.std.fmt(f)
    }
}

impl From<std_process::Command> for Command {
    fn from(std: std_process::Command) -> Self {
        Self {
            std,
            kill_on_drop: false,
            stdin_set: false,
            stdout_set: false,
            stderr_set: false,
        }
    }
}

impl Command {
    /// A command running `program`.
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        std_process::Command::new(program).into()
    }

    /// The `std` command.
    #[must_use]
    pub const fn as_std(&self) -> &std_process::Command {
        &self.std
    }

    /// The `std` command, mutably.
    pub const fn as_std_mut(&mut self) -> &mut std_process::Command {
        &mut self.std
    }

    /// Adds an argument.
    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.std.arg(arg);
        self
    }

    /// Adds arguments.
    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.std.args(args);
        self
    }

    /// Sets an environment variable.
    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.std.env(key, value);
        self
    }

    /// Sets environment variables.
    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.std.envs(vars);
        self
    }

    /// Removes an environment variable.
    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        self.std.env_remove(key);
        self
    }

    /// Clears the environment.
    pub fn env_clear(&mut self) -> &mut Self {
        self.std.env_clear();
        self
    }

    /// Sets the working directory.
    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.std.current_dir(dir);
        self
    }

    /// Configures the child's standard input.
    pub fn stdin(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.stdin_set = true;
        self.std.stdin(cfg);
        self
    }

    /// Configures the child's standard output.
    pub fn stdout(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.stdout_set = true;
        self.std.stdout(cfg);
        self
    }

    /// Configures the child's standard error.
    pub fn stderr(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.stderr_set = true;
        self.std.stderr(cfg);
        self
    }

    /// Kills the child when its [`Child`] is dropped before it exits.
    pub const fn kill_on_drop(&mut self, kill_on_drop: bool) -> &mut Self {
        self.kill_on_drop = kill_on_drop;
        self
    }

    /// Puts the child in process group `pgroup` (0: a new group led by the child).
    #[cfg(unix)]
    pub fn process_group(&mut self, pgroup: i32) -> &mut Self {
        self.std.process_group(pgroup);
        self
    }

    /// Sets the child's user id.
    #[cfg(unix)]
    pub fn uid(&mut self, id: u32) -> &mut Self {
        self.std.uid(id);
        self
    }

    /// Sets the child's group id.
    #[cfg(unix)]
    pub fn gid(&mut self, id: u32) -> &mut Self {
        self.std.gid(id);
        self
    }

    /// Sets the child's `argv[0]`.
    #[cfg(unix)]
    pub fn arg0(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.std.arg0(arg);
        self
    }

    /// Runs `f` in the child after `fork`, before `exec`.
    ///
    /// # Safety
    ///
    /// As `std::os::unix::process::CommandExt::pre_exec`: `f` must only do what is
    /// async-signal-safe.
    #[cfg(unix)]
    pub unsafe fn pre_exec<F>(&mut self, f: F) -> &mut Self
    where
        F: FnMut() -> io::Result<()> + Send + Sync + 'static,
    {
        // SAFETY: the caller upholds `pre_exec`'s contract.
        unsafe { self.std.pre_exec(f) };
        self
    }

    /// Starts the child.
    ///
    /// # Errors
    ///
    /// * The spawn error, or outside a runtime
    pub fn spawn(&mut self) -> io::Result<Child> {
        let shared = current().ok_or_else(no_runtime)?;
        let mut child = self.std.spawn()?;
        let stdin = child.stdin.take().map(ChildStdin::new).transpose()?;
        let stdout = child.stdout.take().map(ChildStdout::new).transpose()?;
        let stderr = child.stderr.take().map(ChildStderr::new).transpose()?;
        let exit = ExitWatch::new(&shared, child.id());
        Ok(Child {
            stdin,
            stdout,
            stderr,
            inner: Some(Inner {
                child,
                exit,
                kill_on_drop: self.kill_on_drop,
                status: None,
            }),
        })
    }

    /// Runs the child to completion with its output captured (stdin from `/dev/null` unless
    /// configured).
    ///
    /// # Errors
    ///
    /// * The spawn or I/O error
    pub async fn output(&mut self) -> io::Result<Output> {
        if !self.stdin_set {
            self.std.stdin(Stdio::null());
        }
        if !self.stdout_set {
            self.std.stdout(Stdio::piped());
        }
        if !self.stderr_set {
            self.std.stderr(Stdio::piped());
        }
        self.spawn()?.wait_with_output().await
    }

    /// Runs the child to completion, returning its exit status.
    ///
    /// # Errors
    ///
    /// * The spawn or wait error
    pub async fn status(&mut self) -> io::Result<ExitStatus> {
        let mut child = self.spawn()?;
        drop(child.stdin.take());
        child.wait().await
    }
}

/// How a child's exit is noticed.
enum ExitWatch {
    /// The driver reports the exit (`EVFILT_PROC`).
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly"
    ))]
    Kqueue {
        shared: Arc<Shared>,
        io: Arc<super::driver::ScheduledIo>,
        pid: u32,
    },
    /// The child's pidfd becomes readable on exit.
    #[cfg(target_os = "linux")]
    Pidfd(PollEvented<File>),
    /// A thread blocked in `waitid(WNOWAIT)` reports the exit.
    Thread(Arc<ThreadWatch>),
    /// Already exited when registering.
    #[cfg_attr(any(target_os = "linux", target_os = "android"), allow(dead_code))]
    Exited,
}

#[derive(Default)]
struct ThreadWatch {
    state: Mutex<(bool, Option<Waker>)>,
}

impl ThreadWatch {
    fn start(pid: u32) -> Arc<Self> {
        let watch = Arc::new(Self::default());
        let notify = Arc::clone(&watch);
        let spawned = std::thread::Builder::new()
            .name("switchy-child-exit".to_owned())
            .stack_size(64 * 1024)
            .spawn(move || {
                wait_exit_no_reap(pid);
                notify.set_exited();
            });
        if spawned.is_err() {
            watch.set_exited();
        }
        watch
    }

    fn set_exited(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.0 = true;
        let waker = state.1.take();
        drop(state);
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    fn poll(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.0 {
            return Poll::Ready(());
        }
        state.1 = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// Blocks until `pid` exits, without reaping it.
#[cfg(unix)]
fn wait_exit_no_reap(pid: u32) {
    let id: libc::id_t = pid;
    loop {
        // SAFETY: `siginfo_t` is plain old data, filled by waitid.
        let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
        // SAFETY: waits for `pid` without reaping it (WNOWAIT).
        let ret = unsafe {
            libc::waitid(
                libc::P_PID,
                id,
                &raw mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if ret == 0 || io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            return;
        }
    }
}

impl ExitWatch {
    #[allow(clippy::needless_pass_by_value, unused_variables)]
    fn new(shared: &Arc<Shared>, pid: u32) -> Self {
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly"
        ))]
        {
            match shared.driver.register_process(pid) {
                Ok(io) => {
                    return Self::Kqueue {
                        shared: Arc::clone(shared),
                        io,
                        pid,
                    };
                }
                // The child already exited (and is a zombie): `try_wait` reaps it.
                Err(e) if e.raw_os_error() == Some(libc::ESRCH) => return Self::Exited,
                Err(_) => {}
            }
        }
        #[cfg(target_os = "linux")]
        {
            if let Some(watch) = pidfd(pid) {
                return watch;
            }
        }
        Self::Thread(ThreadWatch::start(pid))
    }

    fn poll_exit(&self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self {
            #[cfg(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "freebsd",
                target_os = "netbsd",
                target_os = "openbsd",
                target_os = "dragonfly"
            ))]
            Self::Kqueue { io, .. } => io
                .poll_ready(cx, super::driver::Direction::Read)
                .map_ok(drop),
            #[cfg(target_os = "linux")]
            Self::Pidfd(io) => io
                .registration()
                .poll_ready(cx, super::driver::Direction::Read),
            Self::Thread(watch) => watch.poll(cx).map(Ok),
            Self::Exited => Poll::Ready(Ok(())),
        }
    }
}

impl Drop for ExitWatch {
    fn drop(&mut self) {
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "netbsd",
            target_os = "openbsd",
            target_os = "dragonfly"
        ))]
        if let Self::Kqueue { shared, io, pid } = self {
            shared.driver.deregister_process(*pid, io);
        }
    }
}

#[cfg(target_os = "linux")]
fn pidfd(pid: u32) -> Option<ExitWatch> {
    use std::os::fd::FromRawFd;

    let pid = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: plain syscall; returns a new descriptor we own, or -1.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
    if fd < 0 {
        return None;
    }
    let fd = libc::c_int::try_from(fd).ok()?;
    // SAFETY: as above.
    let file = unsafe { File::from_raw_fd(fd) };
    set_nonblocking(file.as_raw_fd()).ok()?;
    PollEvented::new(file, Interest::READABLE)
        .ok()
        .map(ExitWatch::Pidfd)
}

struct Inner {
    child: std_process::Child,
    exit: ExitWatch,
    kill_on_drop: bool,
    status: Option<ExitStatus>,
}

/// A running (or finished) child process.
pub struct Child {
    /// The child's standard input, if piped.
    pub stdin: Option<ChildStdin>,
    /// The child's standard output, if piped.
    pub stdout: Option<ChildStdout>,
    /// The child's standard error, if piped.
    pub stderr: Option<ChildStderr>,
    inner: Option<Inner>,
}

impl fmt::Debug for Child {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Child")
            .field("id", &self.id())
            .finish_non_exhaustive()
    }
}

impl Child {
    /// The child's process id, until it has been waited for.
    #[must_use]
    pub fn id(&self) -> Option<u32> {
        self.inner
            .as_ref()
            .filter(|inner| inner.status.is_none())
            .map(|inner| inner.child.id())
    }

    /// The exit status if the child has exited, reaping it; `None` if it still runs.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let Some(inner) = self.inner.as_mut() else {
            return Err(io::Error::other("child already consumed"));
        };
        if let Some(status) = inner.status {
            return Ok(Some(status));
        }
        let status = inner.child.try_wait()?;
        inner.status = status;
        Ok(status)
    }

    /// Waits for the child to exit (closing its stdin first, as Tokio does).
    ///
    /// # Errors
    ///
    /// * The OS error
    ///
    /// # Panics
    ///
    /// * Never: `try_wait` fails first if the child was consumed
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        drop(self.stdin.take());
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            let inner = self.inner.as_ref().expect("checked by try_wait");
            std::future::poll_fn(|cx| inner.exit.poll_exit(cx)).await?;
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            // A pidfd or EVFILT_PROC event means the child exited; a spurious one (or a
            // watch thread that could not wait) falls back to polling the status.
            if matches!(
                self.inner.as_ref().map(|inner| &inner.exit),
                Some(ExitWatch::Thread(_) | ExitWatch::Exited)
            ) {
                crate::shared::task::yield_now().await;
            } else {
                // Re-arm through a fresh watch: the old one stays ready.
                let pid = self.inner.as_ref().map(|inner| inner.child.id());
                if let (Some(pid), Some(inner)) = (pid, self.inner.as_mut()) {
                    inner.exit = ExitWatch::Thread(ThreadWatch::start(pid));
                }
            }
        }
    }

    /// Sends the child a kill signal without waiting.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn start_kill(&mut self) -> io::Result<()> {
        let Some(inner) = self.inner.as_mut() else {
            return Err(io::Error::other("child already consumed"));
        };
        if inner.status.is_some() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid argument: can't kill an exited process",
            ));
        }
        inner.child.kill()
    }

    /// Kills the child and waits for it.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub async fn kill(&mut self) -> io::Result<()> {
        self.start_kill()?;
        self.wait().await.map(drop)
    }

    /// Waits for the child, collecting its piped stdout and stderr.
    ///
    /// # Errors
    ///
    /// * The OS or I/O error
    pub async fn wait_with_output(mut self) -> io::Result<Output> {
        async fn read_all<R: AsyncRead + Unpin>(reader: Option<R>) -> io::Result<Vec<u8>> {
            let mut buf = Vec::new();
            if let Some(mut reader) = reader {
                reader.read_to_end(&mut buf).await?;
            }
            Ok(buf)
        }
        drop(self.stdin.take());
        let stdout = read_all(self.stdout.take());
        let stderr = read_all(self.stderr.take());
        let (stdout, stderr) = crate::join!(stdout, stderr);
        let status = self.wait().await?;
        Ok(Output {
            status,
            stdout: stdout?,
            stderr: stderr?,
        })
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        let Some(mut inner) = self.inner.take() else {
            return;
        };
        if inner.status.is_some() {
            return;
        }
        if let Ok(Some(_)) = inner.child.try_wait() {
            return;
        }
        if inner.kill_on_drop {
            let _ = inner.child.kill();
        }
        // Reap it whenever it exits, so it does not linger as a zombie.
        let mut child = inner.child;
        let _ = std::thread::Builder::new()
            .name("switchy-child-reaper".to_owned())
            .stack_size(64 * 1024)
            .spawn(move || {
                let _ = child.wait();
            });
    }
}

macro_rules! pipe {
    ($name:ident, $std:ty, $interest:expr, $doc:literal) => {
        #[doc = $doc]
        #[derive(Debug)]
        pub struct $name {
            io: PollEvented<File>,
        }

        impl $name {
            fn new(std: $std) -> io::Result<Self> {
                let fd: OwnedFd = std.into();
                set_nonblocking(fd.as_raw_fd())?;
                Ok(Self {
                    io: PollEvented::new(File::from(fd), $interest)?,
                })
            }

            /// Wraps a `std` pipe end on the current runtime.
            ///
            /// # Errors
            ///
            /// * Outside a runtime, or if the OS refuses the registration
            pub fn from_std(std: $std) -> io::Result<Self> {
                Self::new(std)
            }

            /// The pipe end's descriptor, deregistered and set back to blocking.
            ///
            /// # Errors
            ///
            /// * The OS error
            pub fn into_owned_fd(self) -> io::Result<OwnedFd> {
                let file = self.io.into_inner();
                let fd = OwnedFd::from(file);
                // SAFETY: plain fcntl calls on our descriptor.
                unsafe {
                    let flags = libc::fcntl(fd.as_raw_fd(), libc::F_GETFL);
                    if flags >= 0 {
                        libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags & !libc::O_NONBLOCK);
                    }
                }
                Ok(fd)
            }
        }

        impl AsRawFd for $name {
            fn as_raw_fd(&self) -> RawFd {
                self.io.get_ref().as_raw_fd()
            }
        }

        impl AsFd for $name {
            fn as_fd(&self) -> BorrowedFd<'_> {
                self.io.get_ref().as_fd()
            }
        }

        impl TryFrom<$name> for Stdio {
            type Error = io::Error;

            fn try_from(pipe: $name) -> io::Result<Self> {
                pipe.into_owned_fd().map(Self::from)
            }
        }
    };
}

pipe!(
    ChildStdin,
    std_process::ChildStdin,
    Interest::WRITABLE,
    "A child's standard input."
);
pipe!(
    ChildStdout,
    std_process::ChildStdout,
    Interest::READABLE,
    "A child's standard output."
);
pipe!(
    ChildStderr,
    std_process::ChildStderr,
    Interest::READABLE,
    "A child's standard error."
);

impl AsyncWrite for ChildStdin {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.io.poll_write(cx, buf)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        self.io.poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        true
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

impl AsyncRead for ChildStdout {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.io.poll_read(cx, buf)
    }
}

impl AsyncRead for ChildStderr {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.io.poll_read(cx, buf)
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use super::{ExitWatch, pidfd};

    #[test]
    fn a_child_exit_is_watched_through_a_pidfd() {
        let runtime = crate::Builder::new().build().unwrap();
        runtime.block_on(async {
            let mut child = std::process::Command::new("true").spawn().unwrap();
            let watch = pidfd(child.id()).expect("the kernel offers pidfd_open");
            assert!(matches!(watch, ExitWatch::Pidfd(_)));
            std::future::poll_fn(|cx| watch.poll_exit(cx))
                .await
                .unwrap();
            assert!(child.try_wait().unwrap().is_some());
        });
    }
}
