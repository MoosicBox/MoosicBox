//! Child processes of the simulation run, waited for asynchronously.
//!
//! They are `switchy_process`'s: programs registered with
//! `switchy_pty::simulator::register_program`, on simulated threads, with bounded pipes, exit
//! statuses, signals and faults. See that crate's README for what is modelled.

use std::{
    ffi::OsStr,
    fmt, io,
    path::Path,
    pin::Pin,
    task::{Context, Poll},
};

use switchy_process::simulator::Defaults;
use switchy_pty::simulator::host::{self, HostChild, PipeRead, PipeWrite};

use crate::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf},
    simulator::time::{Sleep, sleep},
};

pub use switchy_process::simulator::{ExitStatus, Output, Stdio};

/// Waiting for the kernel, which does some things by itself later (a delayed signal, a fault):
/// a timer polls again by then.
#[derive(Default)]
struct Waiting {
    due: Option<Pin<Box<Sleep>>>,
}

impl fmt::Debug for Waiting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Waiting").finish_non_exhaustive()
    }
}

impl Waiting {
    fn poll<T>(
        &mut self,
        cx: &mut Context<'_>,
        mut attempt: impl FnMut(&Context<'_>) -> Poll<T>,
    ) -> Poll<T> {
        loop {
            if let Poll::Ready(value) = attempt(cx) {
                self.due = None;
                return Poll::Ready(value);
            }
            let Some(due) = host::next_due() else {
                self.due = None;
                return Poll::Pending;
            };
            let mut timer = Box::pin(sleep(
                due.saturating_duration_since(switchy_time::instant_now()),
            ));
            if timer.as_mut().poll(cx).is_pending() {
                self.due = Some(timer);
                return Poll::Pending;
            }
        }
    }
}

/// A process builder, as [`switchy_process::Command`], whose children are waited for
/// asynchronously.
#[derive(Debug)]
pub struct Command {
    command: switchy_process::simulator::Command,
    kill_on_drop: bool,
}

impl From<switchy_process::simulator::Command> for Command {
    fn from(command: switchy_process::simulator::Command) -> Self {
        Self {
            command,
            kill_on_drop: false,
        }
    }
}

impl Command {
    /// A command running `program`, with the run's environment.
    #[must_use]
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        switchy_process::simulator::Command::new(program).into()
    }

    /// The blocking command.
    #[must_use]
    pub const fn as_std(&self) -> &switchy_process::simulator::Command {
        &self.command
    }

    /// The blocking command, mutably.
    pub const fn as_std_mut(&mut self) -> &mut switchy_process::simulator::Command {
        &mut self.command
    }

    /// Adds an argument.
    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.command.arg(arg);
        self
    }

    /// Adds arguments.
    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.command.args(args);
        self
    }

    /// Sets an environment variable.
    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.command.env(key, value);
        self
    }

    /// Sets environment variables.
    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        self.command.envs(vars);
        self
    }

    /// Removes an environment variable.
    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        self.command.env_remove(key);
        self
    }

    /// Clears the environment.
    pub fn env_clear(&mut self) -> &mut Self {
        self.command.env_clear();
        self
    }

    /// Sets the working directory.
    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.command.current_dir(dir);
        self
    }

    /// Configures the child's standard input.
    pub fn stdin(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.command.stdin(cfg);
        self
    }

    /// Configures the child's standard output.
    pub fn stdout(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.command.stdout(cfg);
        self
    }

    /// Configures the child's standard error.
    pub fn stderr(&mut self, cfg: impl Into<Stdio>) -> &mut Self {
        self.command.stderr(cfg);
        self
    }

    /// Kills the child when its [`Child`] is dropped before it exits.
    pub const fn kill_on_drop(&mut self, kill_on_drop: bool) -> &mut Self {
        self.kill_on_drop = kill_on_drop;
        self
    }

    /// Puts the child in process group `group` (0: a new group led by the child).
    pub const fn process_group(&mut self, group: i32) -> &mut Self {
        self.command.set_process_group(group.unsigned_abs());
        self
    }

    /// Accepts Windows' process creation flags, which change nothing in simulation (see
    /// [`switchy_process::windows::CommandExt`]).
    pub const fn creation_flags(&mut self, _flags: u32) -> &mut Self {
        self
    }

    fn start(&mut self, defaults: Defaults) -> io::Result<Child> {
        let mut process = self.command.start(defaults)?;
        Ok(Child {
            stdin: process.stdin.take().map(ChildStdin::new),
            stdout: process.stdout.take().map(ChildStdout::new),
            stderr: process.stderr.take().map(ChildStderr::new),
            process: Some(process),
            kill_on_drop: self.kill_on_drop,
            waiting: Waiting::default(),
        })
    }

    /// Starts the child.
    ///
    /// # Errors
    ///
    /// * As [`host::spawn`]
    pub fn spawn(&mut self) -> io::Result<Child> {
        self.start(Defaults::Inherit)
    }

    /// Runs the child to its end, with its output captured and no input unless configured.
    ///
    /// # Errors
    ///
    /// * As [`Self::spawn`]
    pub async fn output(&mut self) -> io::Result<Output> {
        self.start(Defaults::Capture)?.wait_with_output().await
    }

    /// Runs the child to its end, returning its exit status.
    ///
    /// # Errors
    ///
    /// * As [`Self::spawn`]
    pub async fn status(&mut self) -> io::Result<ExitStatus> {
        self.spawn()?.wait().await
    }
}

/// A running (or finished) child process. One dropped before it was waited for is reaped when
/// it exits (and killed first with [`Command::kill_on_drop`]).
#[derive(Debug)]
pub struct Child {
    /// The child's standard input, if piped.
    pub stdin: Option<ChildStdin>,
    /// The child's standard output, if piped.
    pub stdout: Option<ChildStdout>,
    /// The child's standard error, if piped.
    pub stderr: Option<ChildStderr>,
    /// `None` only while dropping.
    process: Option<HostChild>,
    kill_on_drop: bool,
    waiting: Waiting,
}

// Fallible as the other backends' are.
#[allow(clippy::unnecessary_wraps)]
impl Child {
    const fn process(&mut self) -> &mut HostChild {
        self.process
            .as_mut()
            .expect("the process is there until the child drops")
    }

    /// The child's process id, until it has been waited for.
    #[must_use]
    pub fn id(&self) -> Option<u32> {
        self.process
            .as_ref()
            .filter(|process| process.exit().is_none())
            .map(HostChild::id)
    }

    /// The exit status if the child has exited, reaping it; `None` if it still runs.
    ///
    /// # Errors
    ///
    /// * Never in simulation
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        Ok(self.process().try_wait().map(Into::into))
    }

    /// Waits for the child to exit (closing its stdin first).
    ///
    /// # Errors
    ///
    /// * Never in simulation
    ///
    /// # Panics
    ///
    /// * Never: the process is there until the child drops
    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        drop(self.stdin.take());
        let Self {
            process, waiting, ..
        } = self;
        let process = process
            .as_mut()
            .expect("the process is there until the child drops");
        let exit = std::future::poll_fn(|cx| waiting.poll(cx, |cx| process.poll_exit(cx))).await;
        Ok(exit.into())
    }

    /// Sends the child a kill signal without waiting. Nothing happens if it was already waited
    /// for.
    ///
    /// # Errors
    ///
    /// * Never in simulation
    pub fn start_kill(&mut self) -> io::Result<()> {
        self.process().kill();
        Ok(())
    }

    /// Kills the child and waits for it.
    ///
    /// # Errors
    ///
    /// * As [`Self::start_kill`]
    pub async fn kill(&mut self) -> io::Result<()> {
        self.start_kill()?;
        self.wait().await.map(drop)
    }

    /// Waits for the child, collecting its piped stdout and stderr.
    ///
    /// # Errors
    ///
    /// * Never in simulation
    pub async fn wait_with_output(mut self) -> io::Result<Output> {
        async fn read_all<R: AsyncRead + Unpin>(reader: Option<R>) -> io::Result<Vec<u8>> {
            let mut bytes = Vec::new();
            if let Some(mut reader) = reader {
                reader.read_to_end(&mut bytes).await?;
            }
            Ok(bytes)
        }
        drop(self.stdin.take());
        let stdout = read_all(self.stdout.take());
        let stderr = read_all(self.stderr.take());
        let (stdout, stderr) = crate::join!(stdout, stderr);
        Ok(Output {
            status: self.wait().await?,
            stdout: stdout?,
            stderr: stderr?,
        })
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        if let Some(process) = self.process.take() {
            if self.kill_on_drop {
                process.kill();
            }
            process.reap_later();
        }
    }
}

macro_rules! pipe {
    ($name:ident, $pipe:ty, $doc:literal) => {
        #[doc = $doc]
        #[derive(Debug)]
        pub struct $name {
            pipe: $pipe,
            waiting: Waiting,
        }

        impl $name {
            fn new(pipe: $pipe) -> Self {
                Self {
                    pipe,
                    waiting: Waiting::default(),
                }
            }
        }

        // Fallible, as the operating system's pipes are.
        impl TryFrom<$name> for Stdio {
            type Error = io::Error;

            fn try_from(end: $name) -> io::Result<Self> {
                Ok(end.pipe.into())
            }
        }
    };
}

pipe!(ChildStdin, PipeWrite, "A child's standard input.");
pipe!(ChildStdout, PipeRead, "A child's standard output.");
pipe!(ChildStderr, PipeRead, "A child's standard error.");

impl AsyncWrite for ChildStdin {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        let Self { pipe, waiting } = &mut *self;
        waiting.poll(cx, |cx| pipe.poll_write(cx, bytes))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

fn poll_read(
    pipe: &mut PipeRead,
    waiting: &mut Waiting,
    cx: &mut Context<'_>,
    buffer: &mut ReadBuf<'_>,
) -> Poll<io::Result<()>> {
    waiting
        .poll(cx, |cx| pipe.poll_read(cx, buffer.initialize_unfilled()))
        .map(|read| {
            buffer.advance(read);
            Ok(())
        })
}

impl AsyncRead for ChildStdout {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let Self { pipe, waiting } = &mut *self;
        poll_read(pipe, waiting, cx, buffer)
    }
}

impl AsyncRead for ChildStderr {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let Self { pipe, waiting } = &mut *self;
        poll_read(pipe, waiting, cx, buffer)
    }
}
