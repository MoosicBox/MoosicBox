//! Processes the program under test starts itself, with no terminal: what `std::process` and
//! asynchronous process APIs are built on in simulation (see `switchy_process` and
//! `switchy_async::process`).
//!
//! They are the kernel's processes like any other: programs registered with
//! [`register_program`](super::register_program), on simulated threads, with the run's signals,
//! faults and personality. The program under test itself is the process group [`GROUP`], which
//! its children join unless they get their own.

use std::{
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use switchy_thread::{simulator as scheduler, sync::Mutex};

use super::{
    ChildExit, Kernel, Origin, ProcessState, PtySize, Signal, SpawnCommand, State, Stream, Wait,
    kernel, lock,
};

pub use super::{Personality, personality};

/// The process group and session of the program under test.
pub const GROUP: u32 = 1;

/// What one of a new process's standard streams is connected to.
#[derive(Debug, Clone)]
pub(super) enum Source {
    /// A new pipe, whose other end the program under test gets.
    Pipe,
    /// Something that exists already.
    Stream(Stream),
    /// What the program under test opened.
    Sink(Sink),
}

/// What one of a new process's standard streams is connected to.
#[derive(Debug, Default)]
pub enum Stdio {
    /// The stream of the program that starts it: a whole simulated program's own
    /// ([`super::Process::run_program`]). That of the program under test ends at once, and what
    /// is written to it is kept (see [`inherited_output`]).
    #[default]
    Inherit,
    /// The null device.
    Null,
    /// A new pipe, whose other end [`HostChild`] has.
    Piped,
    /// The reading end of a pipe, usually another process's output.
    Read(PipeRead),
    /// The writing end of a pipe, usually another process's input.
    Write(PipeWrite),
    /// What the program under test opened, such as a file: reading it ends at once, and it
    /// stays open until the run ends.
    Sink(Sink),
}

/// Where a process's output goes that is neither a pipe nor a terminal.
#[derive(Clone)]
pub struct Sink(pub(super) Arc<Mutex<Box<dyn io::Write + Send>>>);

impl std::fmt::Debug for Sink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sink").finish_non_exhaustive()
    }
}

impl Sink {
    /// Output that goes to `output`.
    #[must_use]
    pub fn new(output: impl io::Write + Send + 'static) -> Self {
        Self(Arc::new(Mutex::new(Box::new(output))))
    }
}

impl Stdio {
    /// `own` is the stream of the program that starts the process.
    fn source(&self, own: Stream) -> Source {
        match self {
            Self::Inherit => Source::Stream(own),
            Self::Null => Source::Stream(Stream::Null),
            Self::Piped => Source::Pipe,
            Self::Read(pipe) => Source::Stream(Stream::PipeRead(pipe.pipe)),
            Self::Write(pipe) => Source::Stream(Stream::PipeWrite(pipe.pipe)),
            Self::Sink(sink) => Source::Sink(sink.clone()),
        }
    }
}

/// How to start a process, besides its command.
#[derive(Debug, Default)]
pub struct Options {
    /// Its standard input.
    pub stdin: Stdio,
    /// Its standard output.
    pub stdout: Stdio,
    /// Its standard error.
    pub stderr: Stdio,
    /// The process group it joins, or 0 for one of its own. The program under test's if unset.
    /// Windows has no process groups to signal.
    pub group: Option<u32>,
    /// What it is told its name is (`argv[0]`), if that is not the command's.
    pub arg0: Option<String>,
}

/// Start `command` with `options`. The command's own standard streams and controlling terminal
/// are ignored: they are for processes on a terminal.
///
/// # Errors
///
/// * [`io::ErrorKind::NotFound`] when no registered program has that name
/// * [`io::ErrorKind::WouldBlock`] under [`Faults::spawn`](super::Faults::spawn)
pub fn spawn(command: &SpawnCommand, options: &Options) -> io::Result<HostChild> {
    let kernel = kernel();
    let own = Own::current().map_or([Stream::Host; 3], |own| {
        lock(&kernel.state)
            .processes
            .get(&own.pid)
            .map_or([Stream::Null; 3], |process| process.streams)
    });
    let (pid, pipes) = kernel.spawn(
        command,
        Origin::Host {
            streams: [
                options.stdin.source(own[0]),
                options.stdout.source(own[1]),
                options.stderr.source(own[2]),
            ],
            group: options.group,
            arg0: options.arg0.clone(),
        },
    )?;
    let read = |pipe| PipeRead {
        kernel: Arc::clone(&kernel),
        pipe,
    };
    Ok(HostChild {
        stdin: pipes.stdin.map(|pipe| PipeWrite {
            kernel: Arc::clone(&kernel),
            pipe,
        }),
        stdout: pipes.stdout.map(read),
        stderr: pipes.stderr.map(read),
        kernel,
        pid,
        exit: None,
    })
}

/// Everything processes wrote to standard streams they inherited from the program under test,
/// in order.
#[must_use]
pub fn inherited_output() -> Vec<u8> {
    lock(&kernel().state).inherited.clone()
}

/// When something the kernel does by itself is next due: a delayed signal, a fault.
///
/// A task that waits ([`HostChild::poll_exit`], [`PipeRead::poll_read`], [`PipeWrite::poll_write`])
/// must poll again by then, so it happens even while everything waits.
#[must_use]
pub fn next_due() -> Option<Instant> {
    kernel().next_due()
}

/// A process started with [`spawn`]. Dropping it neither ends nor reaps the process.
#[derive(Debug)]
pub struct HostChild {
    /// The writing end of its standard input, if piped.
    pub stdin: Option<PipeWrite>,
    /// The reading end of its standard output, if piped.
    pub stdout: Option<PipeRead>,
    /// The reading end of its standard error, if piped.
    pub stderr: Option<PipeRead>,
    kernel: Arc<Kernel>,
    pid: u32,
    /// How it exited, once reaped: its id may be another process's from then on.
    exit: Option<ChildExit>,
}

impl HostChild {
    /// Its process id.
    #[must_use]
    pub const fn id(&self) -> u32 {
        self.pid
    }

    /// How it exited, if it was reaped already.
    #[must_use]
    pub const fn exit(&self) -> Option<&ChildExit> {
        self.exit.as_ref()
    }

    /// Reap it if it exited.
    fn reap(state: &mut State, pid: u32) -> Wait<ChildExit> {
        match state.processes.get(&pid).map(|process| &process.state) {
            Some(ProcessState::Zombie(exit)) => {
                let exit = exit.clone();
                state.processes.remove(&pid);
                Wait::Done(exit)
            }
            Some(ProcessState::Running) => Wait::Again,
            None => unreachable!("only this handle reaps process {pid}"),
        }
    }

    /// How it exited, reaping it, or `None` while it runs.
    pub fn try_wait(&mut self) -> Option<ChildExit> {
        if self.exit.is_none() {
            self.kernel.switch();
            let reaped = Self::reap(&mut lock(&self.kernel.state), self.pid);
            if let Wait::Done(exit) = reaped {
                self.exit = Some(exit);
            }
        }
        self.exit.clone()
    }

    /// Wait for it to exit, and reap it.
    pub fn wait(&mut self) -> ChildExit {
        if let Some(exit) = &self.exit {
            return exit.clone();
        }
        self.kernel.switch();
        let pid = self.pid;
        let exit = self
            .kernel
            .wait_for(None, |state| Self::reap(state, pid))
            .unwrap_or_else(|| unreachable!("waits without a deadline do not time out"));
        self.exit = Some(exit.clone());
        exit
    }

    /// Wait for it to exit from a task, and reap it. See [`next_due`].
    pub fn poll_exit(&mut self, cx: &Context<'_>) -> Poll<ChildExit> {
        if let Some(exit) = &self.exit {
            return Poll::Ready(exit.clone());
        }
        let pid = self.pid;
        let exit = self.kernel.poll_for(cx, |state| Self::reap(state, pid));
        if let Poll::Ready(exit) = &exit {
            self.exit = Some(exit.clone());
        }
        exit
    }

    /// Kill it (`SIGKILL`, or `TerminateProcess` on Windows). Nothing happens if it exited.
    pub fn kill(&self) {
        if self.exit.is_some() {
            return;
        }
        self.kernel.switch();
        let mut state = lock(&self.kernel.state);
        self.kernel.send(&mut state, self.pid, Signal::Kill);
        drop(state);
        self.kernel.wake();
    }

    /// Have the process reaped when it exits, as a program does that waits for its children in
    /// the background.
    pub fn reap_later(self) {
        if self.exit.is_some() {
            return;
        }
        let mut state = lock(&self.kernel.state);
        if let Some(process) = state.processes.get_mut(&self.pid) {
            process.waited = false;
            if matches!(process.state, ProcessState::Zombie(_)) {
                state.processes.remove(&self.pid);
            }
        }
        drop(state);
    }
}

/// The reading end of a pipe.
#[derive(Debug)]
pub struct PipeRead {
    kernel: Arc<Kernel>,
    pipe: u64,
}

impl PipeRead {
    pub(super) fn attempt(state: &mut State, pipe: u64, buffer: &mut [u8]) -> Wait<usize> {
        let Some(pipe) = state.pipes.get_mut(&pipe) else {
            return Wait::Done(0);
        };
        let mut read = 0;
        while read < buffer.len()
            && let Some(byte) = pipe.buffer.pop_front()
        {
            buffer[read] = byte;
            read += 1;
        }
        if read > 0 || pipe.writers == 0 || buffer.is_empty() {
            Wait::Done(read)
        } else {
            Wait::Again
        }
    }

    /// Read what there is, waiting for something. 0 is the end: nothing has the writing end.
    pub fn read(&mut self, buffer: &mut [u8]) -> usize {
        self.kernel.switch();
        let most = self.kernel.cut(buffer.len());
        let pipe = self.pipe;
        self.kernel
            .wait_for(None, |state| {
                Self::attempt(state, pipe, &mut buffer[..most])
            })
            .unwrap_or_else(|| unreachable!("reads without a deadline do not time out"))
    }

    /// As [`Self::read`], from a task. See [`next_due`].
    pub fn poll_read(&mut self, cx: &Context<'_>, buffer: &mut [u8]) -> Poll<usize> {
        let most = self.kernel.cut(buffer.len());
        let pipe = self.pipe;
        self.kernel
            .poll_for(cx, |state| Self::attempt(state, pipe, &mut buffer[..most]))
    }
}

impl Drop for PipeRead {
    fn drop(&mut self) {
        Kernel::release_own(&mut lock(&self.kernel.state), Stream::PipeRead(self.pipe));
        self.kernel.wake();
    }
}

/// The writing end of a pipe.
#[derive(Debug)]
pub struct PipeWrite {
    kernel: Arc<Kernel>,
    pipe: u64,
}

impl PipeWrite {
    pub(super) fn attempt(state: &mut State, pipe: u64, bytes: &[u8]) -> Wait<io::Result<usize>> {
        let broken = || Wait::Done(Err(io::Error::from(io::ErrorKind::BrokenPipe)));
        if bytes.is_empty() {
            return Wait::Done(Ok(0));
        }
        let Some(pipe) = state.pipes.get_mut(&pipe) else {
            return broken();
        };
        if pipe.readers == 0 {
            return broken();
        }
        let room = pipe
            .capacity
            .saturating_sub(pipe.buffer.len())
            .min(bytes.len());
        if room == 0 {
            return Wait::Again;
        }
        pipe.buffer.extend(&bytes[..room]);
        pipe.written.extend(&bytes[..room]);
        Wait::Done(Ok(room))
    }

    /// Write what there is room for, waiting for some.
    ///
    /// # Errors
    ///
    /// * [`io::ErrorKind::BrokenPipe`] when nothing has the reading end
    pub fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.kernel.switch();
        let most = self.kernel.cut(bytes.len());
        let pipe = self.pipe;
        self.kernel
            .wait_for(None, |state| Self::attempt(state, pipe, &bytes[..most]))
            .unwrap_or_else(|| unreachable!("writes without a deadline do not time out"))
    }

    /// As [`Self::write`], from a task. See [`next_due`].
    ///
    /// # Errors
    ///
    /// * As [`Self::write`]
    pub fn poll_write(&mut self, cx: &Context<'_>, bytes: &[u8]) -> Poll<io::Result<usize>> {
        let most = self.kernel.cut(bytes.len());
        let pipe = self.pipe;
        self.kernel
            .poll_for(cx, |state| Self::attempt(state, pipe, &bytes[..most]))
    }
}

impl Drop for PipeWrite {
    fn drop(&mut self) {
        Kernel::release_own(&mut lock(&self.kernel.state), Stream::PipeWrite(self.pipe));
        self.kernel.wake();
    }
}

/// Read `pipes` to their ends, whichever has something first, so that a process writing to one
/// never waits for another to be read.
pub fn read_all(mut pipes: Vec<(&mut PipeRead, &mut Vec<u8>)>) {
    let kernel = kernel();
    let mut buffer = [0_u8; 4096];
    while !pipes.is_empty() {
        kernel.switch();
        let read = kernel.wait_for(None, |state| {
            for (index, (pipe, _)) in pipes.iter().enumerate() {
                if let Wait::Done(read) = PipeRead::attempt(state, pipe.pipe, &mut buffer) {
                    return Wait::Done((index, read));
                }
            }
            Wait::Again
        });
        let Some((index, read)) = read else {
            unreachable!("reads without a deadline do not time out");
        };
        if read == 0 {
            pipes.remove(index);
        } else {
            pipes[index].1.extend_from_slice(&buffer[..read]);
        }
    }
}

impl Kernel {
    /// How much of a transfer of `length` bytes happens at once, under
    /// [`Faults::short`](super::Faults::short).
    fn cut(&self, length: usize) -> usize {
        let short = lock(&self.state).config.faults.short;
        if length > 1 && self.chance(short) {
            1 + lock(&self.rng).index(length - 1)
        } else {
            length
        }
    }
}

/// The process a whole program runs as ([`super::Process::run_program`]), for the program itself.
pub(super) struct Own {
    pub(super) kernel: Arc<Kernel>,
    pub(super) pid: u32,
    pub(super) ended: Arc<super::Ended>,
}

impl Own {
    /// That of the current thread, if it belongs to one.
    fn current() -> Option<Arc<Self>> {
        switchy_simulation::process::current()?;
        Some(switchy_simulation::process::state_with(|| {
            unreachable!("made before the program's main thread starts")
        }))
    }

    /// Wait to be ended with the process.
    fn over(&self) -> ! {
        loop {
            self.kernel.wait_for(None, |_| Wait::<()>::Again);
        }
    }

    /// What a call gives once the process has ended. It never returns, so that the thread ends
    /// where it is, except to a destructor that runs because the thread has: that one gets
    /// `unwinding`, as waiting would keep the thread, with all its stack still has, for good.
    fn after_the_end<T>(&self, unwinding: T) -> T {
        if std::thread::panicking() {
            return unwinding;
        }
        self.over()
    }
}

/// Read the standard input of the whole program the current thread belongs to, or `None` if it
/// belongs to none. 0 is the end.
#[must_use]
pub fn read_input(buffer: &mut [u8]) -> Option<usize> {
    let own = Own::current()?;
    let read = own.kernel.read_input(own.pid, buffer);
    Some(read.unwrap_or_else(|_| own.after_the_end(0)))
}

/// Write all of `bytes` to the standard output (`fd` 1) or error (`fd` 2) of the whole program
/// the current thread belongs to, or `None` if it belongs to none.
///
/// # Errors
///
/// * As [`super::Process::write_fd`]
#[must_use]
pub fn write_output(fd: usize, bytes: &[u8]) -> Option<io::Result<()>> {
    let own = Own::current()?;
    let written = own.kernel.write_output(own.pid, fd, bytes);
    Some(written.unwrap_or_else(|_| own.after_the_end(Ok(()))))
}

/// Whether standard stream `fd` of the whole program the current thread belongs to is a
/// terminal, or `None` if it belongs to none.
#[must_use]
pub fn is_terminal(fd: usize) -> Option<bool> {
    let own = Own::current()?;
    let is_terminal = lock(&own.kernel.state)
        .processes
        .get(&own.pid)
        .is_some_and(|process| matches!(process.streams[fd.min(2)], Stream::Terminal(_)));
    Some(is_terminal)
}

/// End the whole program the current thread belongs to with exit code `code`, as
/// `std::process::exit`. Returns if it belongs to none.
pub fn exit(code: i32) {
    if let Some(own) = Own::current() {
        own.ended.set(&own.kernel, Ok(code));
        own.over();
    }
}

/// The terminal of a whole program (`/dev/tty`), for one that takes it over: raw mode, its size,
/// and waiting for input and for what else can end such a wait.
pub struct Terminal {
    own: Arc<Own>,
    id: u64,
    /// The last resize the program was told of.
    resizes: u64,
    woken: Arc<AtomicBool>,
}

impl std::fmt::Debug for Terminal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Terminal").finish_non_exhaustive()
    }
}

/// What ended a [`Terminal::wait`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalInput {
    /// This many bytes were read. 0 is the end: the terminal hung up.
    Read(usize),
    /// The terminal's size was set.
    Resized,
    /// A [`TerminalWaker`] woke it.
    Woken,
    /// It took as long as it may.
    TimedOut,
}

/// Ends a [`Terminal::wait`], or the next one if there is none, from any thread.
#[derive(Clone)]
pub struct TerminalWaker {
    kernel: Arc<Kernel>,
    woken: Arc<AtomicBool>,
}

impl std::fmt::Debug for TerminalWaker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalWaker").finish_non_exhaustive()
    }
}

impl TerminalWaker {
    /// End the wait.
    pub fn wake(&self) {
        self.woken.store(true, Ordering::SeqCst);
        self.kernel.wake();
    }
}

impl Terminal {
    /// The terminal of the whole program the current thread belongs to.
    ///
    /// # Errors
    ///
    /// * [`io::ErrorKind::NotFound`] if it has none, or the thread belongs to no program
    pub fn open() -> io::Result<Self> {
        let missing = || io::Error::new(io::ErrorKind::NotFound, "the process has no terminal");
        let own = Own::current().ok_or_else(missing)?;
        own.kernel.switch();
        let state = lock(&own.kernel.state);
        let id = state
            .processes
            .get(&own.pid)
            .and_then(super::Proc::terminal);
        let id = id.ok_or_else(missing)?;
        let resizes = state.terminals.get(&id).ok_or_else(missing)?.resizes;
        drop(state);
        Ok(Self {
            own,
            id,
            resizes,
            woken: Arc::default(),
        })
    }

    /// Do `what` with the terminal.
    fn with<T>(&self, what: impl FnOnce(&mut super::Terminal) -> T) -> io::Result<T> {
        self.own.kernel.switch();
        lock(&self.own.kernel.state)
            .terminals
            .get_mut(&self.id)
            .map(what)
            .ok_or_else(|| io::Error::other("the terminal is gone"))
    }

    /// Its size.
    ///
    /// # Errors
    ///
    /// * If the terminal is gone
    pub fn size(&self) -> io::Result<PtySize> {
        self.with(|terminal| terminal.size)
    }

    /// As [`super::Process::set_raw`].
    ///
    /// # Errors
    ///
    /// * If the terminal is gone
    pub fn set_raw(&self, raw: bool) -> io::Result<()> {
        self.with(|terminal| terminal.set_raw(raw))
    }

    /// Whether what is typed shows, as `ECHO` says, from now on. Everything else about the terminal
    /// stays as it is. Returns whether it did before.
    ///
    /// # Errors
    ///
    /// * If the terminal is gone
    pub fn set_echo(&self, echo: bool) -> io::Result<bool> {
        self.with(|terminal| std::mem::replace(&mut terminal.echo, echo))
    }

    /// Drop what was typed and not read yet, as `tcflush` does.
    ///
    /// # Errors
    ///
    /// * If the terminal is gone
    pub fn discard_input(&self) -> io::Result<()> {
        self.with(|terminal| {
            terminal.input.clear();
            terminal.line.clear();
        })
    }

    /// Write all of `bytes` to it, whatever the program's standard streams are, waiting while it
    /// is full.
    ///
    /// # Errors
    ///
    /// * [`io::ErrorKind::BrokenPipe`] when nothing reads the terminal any more
    pub fn write(&self, bytes: &[u8]) -> io::Result<()> {
        let written = self
            .own
            .kernel
            .write_stream(self.own.pid, Stream::Terminal(self.id), bytes);
        written.unwrap_or_else(|_| self.own.after_the_end(Ok(())))
    }

    /// Ends this terminal's waits.
    #[must_use]
    pub fn waker(&self) -> TerminalWaker {
        TerminalWaker {
            kernel: Arc::clone(&self.own.kernel),
            woken: Arc::clone(&self.woken),
        }
    }

    /// Wait for input, which goes to `buffer`, or for something else to happen: at most
    /// `timeout` of simulated time, or for as long as it takes.
    pub fn wait(&mut self, buffer: &mut [u8], timeout: Option<Duration>) -> TerminalInput {
        let kernel = Arc::clone(&self.own.kernel);
        kernel.switch();
        let deadline = timeout.and_then(scheduler::deadline_after);
        let ended = kernel.wait_for(deadline, |state| {
            let process = state.processes.get(&self.own.pid);
            if process.is_none_or(|process| process.fatal.is_some()) {
                return Wait::Done(None);
            }
            let Some(terminal) = state.terminals.get_mut(&self.id) else {
                return Wait::Done(Some(TerminalInput::Read(0)));
            };
            if let Some(read) = terminal.read(buffer) {
                return Wait::Done(Some(TerminalInput::Read(read)));
            }
            if terminal.resizes != self.resizes {
                self.resizes = terminal.resizes;
                return Wait::Done(Some(TerminalInput::Resized));
            }
            if self.woken.swap(false, Ordering::SeqCst) {
                return Wait::Done(Some(TerminalInput::Woken));
            }
            Wait::Again
        });
        match ended {
            Some(Some(input)) => input,
            Some(None) => self.own.after_the_end(TerminalInput::Read(0)),
            None => TerminalInput::TimedOut,
        }
    }
}
