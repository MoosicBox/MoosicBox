//! Child processes on Windows.
//!
//! A child's exit is waited for by a small thread blocked in `WaitForSingleObject` on a
//! duplicate of its process handle, which wakes the waiting task. Its piped standard streams
//! are anonymous pipes (not overlapped), read and written on the blocking pool.

use std::{
    ffi::OsStr,
    fmt, io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
        process::CommandExt,
    },
    path::Path,
    pin::Pin,
    process as std_process,
    sync::{Arc, Mutex, PoisonError},
    task::{Context, Poll, Waker},
};

use windows_sys::Win32::{
    Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle},
    System::Threading::{GetCurrentProcess, INFINITE, WaitForSingleObject},
};

pub use std::process::{ExitStatus, Output, Stdio};

use super::{blocking_io::Blocking, no_runtime, scheduler::current};
use crate::shared::io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf};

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

    /// Sets the process creation flags.
    pub fn creation_flags(&mut self, flags: u32) -> &mut Self {
        self.std.creation_flags(flags);
        self
    }

    /// Kills the child when its [`Child`] is dropped before it exits.
    pub const fn kill_on_drop(&mut self, kill_on_drop: bool) -> &mut Self {
        self.kill_on_drop = kill_on_drop;
        self
    }

    /// Starts the child.
    ///
    /// # Errors
    ///
    /// * The spawn error, or outside a runtime
    pub fn spawn(&mut self) -> io::Result<Child> {
        current().ok_or_else(no_runtime)?;
        let mut child = self.std.spawn()?;
        let exit = ExitWatch::start(&child)?;
        Ok(Child {
            stdin: child.stdin.take().map(|p| ChildStdin(Blocking::new(p))),
            stdout: child.stdout.take().map(|p| ChildStdout(Blocking::new(p))),
            stderr: child.stderr.take().map(|p| ChildStderr(Blocking::new(p))),
            inner: Some(Inner {
                child,
                exit,
                kill_on_drop: self.kill_on_drop,
                status: None,
            }),
        })
    }

    /// Runs the child to completion with its output captured (stdin null unless configured).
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

#[derive(Default)]
struct ExitState {
    exited: bool,
    waker: Option<Waker>,
}

/// Wakes the waiting task when the child's process handle is signalled.
struct ExitWatch {
    state: Arc<Mutex<ExitState>>,
}

impl ExitWatch {
    fn start(child: &std_process::Child) -> io::Result<Self> {
        let mut duplicate = std::ptr::null_mut();
        // SAFETY: duplicates the child's live process handle into a new handle we own.
        let ok = unsafe {
            DuplicateHandle(
                GetCurrentProcess(),
                child.as_raw_handle(),
                GetCurrentProcess(),
                &raw mut duplicate,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the duplicate is new and owned here.
        let handle = unsafe { OwnedHandle::from_raw_handle(duplicate) };
        let state = Arc::new(Mutex::new(ExitState::default()));
        let notify = Arc::clone(&state);
        std::thread::Builder::new()
            .name("switchy-child-exit".to_owned())
            .stack_size(64 * 1024)
            .spawn(move || {
                // SAFETY: waits on our duplicate of the process handle.
                unsafe { WaitForSingleObject(handle.as_raw_handle(), INFINITE) };
                let mut state = notify.lock().unwrap_or_else(PoisonError::into_inner);
                state.exited = true;
                let waker = state.waker.take();
                drop(state);
                if let Some(waker) = waker {
                    waker.wake();
                }
            })?;
        Ok(Self { state })
    }

    fn poll_exit(&self, cx: &mut Context<'_>) -> Poll<()> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.exited {
            return Poll::Ready(());
        }
        state.waker = Some(cx.waker().clone());
        Poll::Pending
    }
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

    /// The child's process handle, until it has been waited for.
    #[must_use]
    pub fn raw_handle(&self) -> Option<RawHandle> {
        self.inner
            .as_ref()
            .filter(|inner| inner.status.is_none())
            .map(|inner| inner.child.as_raw_handle())
    }

    /// The exit status if the child has exited; `None` if it still runs.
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

    /// Waits for the child to exit (closing its stdin first).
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
            std::future::poll_fn(|cx| inner.exit.poll_exit(cx)).await;
        }
    }

    /// Terminates the child without waiting. Nothing happens if it was already waited for.
    ///
    /// # Errors
    ///
    /// * The OS error
    pub fn start_kill(&mut self) -> io::Result<()> {
        let Some(inner) = self.inner.as_mut() else {
            return Err(io::Error::other("child already consumed"));
        };
        if inner.status.is_some() {
            return Ok(());
        }
        inner.child.kill()
    }

    /// Terminates the child and waits for it.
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
        if let Some(mut inner) = self.inner.take()
            && inner.status.is_none()
            && inner.kill_on_drop
            && !matches!(inner.child.try_wait(), Ok(Some(_)))
        {
            let _ = inner.child.kill();
        }
    }
}

/// A child's standard input.
#[derive(Debug)]
pub struct ChildStdin(Blocking<std_process::ChildStdin>);

/// A child's standard output.
#[derive(Debug)]
pub struct ChildStdout(Blocking<std_process::ChildStdout>);

/// A child's standard error.
#[derive(Debug)]
pub struct ChildStderr(Blocking<std_process::ChildStderr>);

impl TryFrom<ChildStdin> for Stdio {
    type Error = io::Error;

    fn try_from(pipe: ChildStdin) -> io::Result<Self> {
        pipe.0.into_inner().map(Self::from)
    }
}

macro_rules! into_stdio {
    ($name:ident) => {
        /// Fails if a read is under way or its bytes were not all taken: the next process would
        /// miss them.
        impl TryFrom<$name> for Stdio {
            type Error = io::Error;

            fn try_from(pipe: $name) -> io::Result<Self> {
                if pipe.0.has_unread() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "bytes read from the pipe were not taken",
                    ));
                }
                pipe.0.into_inner().map(Self::from)
            }
        }
    };
}

into_stdio!(ChildStdout);
into_stdio!(ChildStderr);

impl AsyncWrite for ChildStdin {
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

impl AsyncRead for ChildStdout {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_read(cx, buf)
    }
}

impl AsyncRead for ChildStderr {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_read(cx, buf)
    }
}
