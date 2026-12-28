//! Processes of the simulation run, with `std::process`'s API.

use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fmt, io,
    io::{Read, Write},
    path::{Path, PathBuf},
};

use switchy_pty::{
    ChildExit, SpawnCommand,
    simulator::host::{HostChild, Options, PipeRead, PipeWrite},
};

/// The simulated kernel's side of these processes, for an asynchronous API on top of them.
pub use switchy_pty::simulator::host;
pub use switchy_simulation::process::current;

/// Run a whole program as the simulated process `process`, and return its exit code.
///
/// `main`, with every thread and runtime it starts, sees the process's arguments and
/// environment (`switchy_env`), its id ([`crate::id`]), and process-wide state of its own
/// (`switchy_simulation::process`). See [`switchy_pty::simulator::Process::run_program`].
///
/// # Panics
///
/// * If `main` does
pub fn run_program(
    process: &mut switchy_pty::simulator::Process,
    main: impl FnOnce() -> i32 + Send + 'static,
) -> i32 {
    let environment = process.environment().to_vec();
    process.run_program(move || {
        switchy_env::simulator::isolate(environment);
        main()
    })
}

/// How a process ended, as `std::process::ExitStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ExitStatus {
    code: u32,
    signal: Option<i32>,
}

impl ExitStatus {
    /// Whether it exited with code 0.
    #[must_use]
    pub const fn success(&self) -> bool {
        self.code == 0 && self.signal.is_none()
    }

    /// Its exit code, or `None` if a signal ended it.
    #[must_use]
    pub const fn code(&self) -> Option<i32> {
        if self.signal.is_some() {
            None
        } else {
            Some(i32::from_ne_bytes(self.code.to_ne_bytes()))
        }
    }
}

impl From<ChildExit> for ExitStatus {
    fn from(exit: ChildExit) -> Self {
        Self {
            code: exit.exit_code(),
            signal: exit.signal_number(),
        }
    }
}

/// A real process's status, for code that also hears about those.
impl From<std::process::ExitStatus> for ExitStatus {
    fn from(status: std::process::ExitStatus) -> Self {
        ChildExit::from(status).into()
    }
}

impl fmt::Display for ExitStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.signal {
            Some(signal) => write!(f, "signal: {signal}"),
            None => write!(f, "exit status: {}", self.code),
        }
    }
}

/// A finished process's status and captured output, as `std::process::Output`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Output {
    /// How it ended.
    pub status: ExitStatus,
    /// What it wrote to standard output.
    pub stdout: Vec<u8>,
    /// What it wrote to standard error.
    pub stderr: Vec<u8>,
}

/// What a standard stream is connected to, as `std::process::Stdio`.
#[derive(Debug)]
pub struct Stdio(host::Stdio);

impl Stdio {
    /// A new pipe between the parent and the child.
    #[must_use]
    pub const fn piped() -> Self {
        Self(host::Stdio::Piped)
    }

    /// The parent's own stream.
    #[must_use]
    pub const fn inherit() -> Self {
        Self(host::Stdio::Inherit)
    }

    /// The null device.
    #[must_use]
    pub const fn null() -> Self {
        Self(host::Stdio::Null)
    }
}

impl From<PipeRead> for Stdio {
    fn from(pipe: PipeRead) -> Self {
        Self(host::Stdio::Read(pipe))
    }
}

impl From<PipeWrite> for Stdio {
    fn from(pipe: PipeWrite) -> Self {
        Self(host::Stdio::Write(pipe))
    }
}

impl From<host::Sink> for Stdio {
    fn from(sink: host::Sink) -> Self {
        Self(host::Stdio::Sink(sink))
    }
}

/// Which streams a command that says nothing about them gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Defaults {
    /// The parent's, as `spawn` and `status` do.
    Inherit,
    /// No input, and captured output, as `output` does.
    Capture,
}

/// A process builder, as `std::process::Command`.
#[derive(Debug)]
pub struct Command {
    program: OsString,
    args: Vec<OsString>,
    env_clear: bool,
    /// Set (`Some`) and removed (`None`) variables.
    env: BTreeMap<OsString, Option<OsString>>,
    dir: Option<PathBuf>,
    options: Options,
    /// Which of [`Self::options`]' streams were chosen: input, output, error.
    chosen: [bool; 3],
}

impl Command {
    /// A command running `program`, with the run's environment.
    #[must_use]
    pub fn new(program: impl AsRef<OsStr>) -> Self {
        Self {
            program: program.as_ref().to_owned(),
            args: Vec::new(),
            env_clear: false,
            env: BTreeMap::new(),
            dir: None,
            options: Options::default(),
            chosen: [false; 3],
        }
    }

    /// Adds an argument.
    pub fn arg(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
        self.args.push(arg.as_ref().to_owned());
        self
    }

    /// Adds arguments.
    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args
            .extend(args.into_iter().map(|arg| arg.as_ref().to_owned()));
        self
    }

    /// Sets an environment variable.
    pub fn env(&mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> &mut Self {
        self.env
            .insert(key.as_ref().to_owned(), Some(value.as_ref().to_owned()));
        self
    }

    /// Sets environment variables.
    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        for (key, value) in vars {
            self.env(key, value);
        }
        self
    }

    /// Removes an environment variable.
    pub fn env_remove(&mut self, key: impl AsRef<OsStr>) -> &mut Self {
        if self.env_clear {
            self.env.remove(key.as_ref());
        } else {
            self.env.insert(key.as_ref().to_owned(), None);
        }
        self
    }

    /// Starts from an empty environment.
    pub fn env_clear(&mut self) -> &mut Self {
        self.env_clear = true;
        self.env.clear();
        self
    }

    /// Sets the working directory.
    pub fn current_dir(&mut self, dir: impl AsRef<Path>) -> &mut Self {
        self.dir = Some(dir.as_ref().to_owned());
        self
    }

    /// Connects standard input.
    pub fn stdin(&mut self, stdio: impl Into<Stdio>) -> &mut Self {
        self.options.stdin = stdio.into().0;
        self.chosen[0] = true;
        self
    }

    /// Connects standard output.
    pub fn stdout(&mut self, stdio: impl Into<Stdio>) -> &mut Self {
        self.options.stdout = stdio.into().0;
        self.chosen[1] = true;
        self
    }

    /// Connects standard error.
    pub fn stderr(&mut self, stdio: impl Into<Stdio>) -> &mut Self {
        self.options.stderr = stdio.into().0;
        self.chosen[2] = true;
        self
    }

    /// The program.
    #[must_use]
    pub fn get_program(&self) -> &OsStr {
        &self.program
    }

    /// The arguments, without the program.
    pub fn get_args(&self) -> impl ExactSizeIterator<Item = &OsStr> {
        self.args.iter().map(OsString::as_os_str)
    }

    /// The variables set (`Some`) and removed (`None`), by name.
    pub fn get_envs(&self) -> impl ExactSizeIterator<Item = (&OsStr, Option<&OsStr>)> {
        self.env
            .iter()
            .map(|(key, value)| (key.as_os_str(), value.as_deref()))
    }

    /// The working directory, if set.
    #[must_use]
    pub fn get_current_dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// The process group the child joins (0: one of its own).
    pub const fn set_process_group(&mut self, group: u32) {
        self.options.group = Some(group);
    }

    /// What the child is told its name is, in place of the program.
    pub fn set_arg0(&mut self, arg0: &OsStr) {
        self.options.arg0 = Some(arg0.to_string_lossy().into_owned());
    }

    /// Starts the child on the run's kernel: what [`Self::spawn`] and the asynchronous
    /// `Command` of `switchy_async` are built on.
    ///
    /// # Errors
    ///
    /// * As [`host::spawn`]
    pub fn start(&mut self, defaults: Defaults) -> io::Result<HostChild> {
        let streams = [
            (&mut self.options.stdin, host::Stdio::Null),
            (&mut self.options.stdout, host::Stdio::Piped),
            (&mut self.options.stderr, host::Stdio::Piped),
        ];
        for ((stream, captured), chosen) in streams.into_iter().zip(self.chosen) {
            if !chosen {
                *stream = match defaults {
                    Defaults::Inherit => host::Stdio::Inherit,
                    Defaults::Capture => captured,
                };
            }
        }
        let mut command = SpawnCommand::new(&self.program);
        command.args(&self.args).env_clear().exact_environment();
        if !self.env_clear {
            for (key, value) in switchy_env::simulator::vars() {
                command.env(key, value);
            }
        }
        for (key, value) in &self.env {
            match value {
                Some(value) => command.env(key, value),
                None => command.env_remove(key),
            };
        }
        if let Some(dir) = &self.dir {
            command.cwd(dir);
        } else if let Some(parent) = switchy_simulation::process::current() {
            command.cwd(parent.current_dir());
        }
        host::spawn(&command, &self.options)
    }

    /// Starts the child, with the parent's streams unless configured.
    ///
    /// # Errors
    ///
    /// * As [`Self::start`]
    pub fn spawn(&mut self) -> io::Result<Child> {
        self.start(Defaults::Inherit).map(Child::new)
    }

    /// Runs the child to its end, with its output captured and no input unless configured.
    ///
    /// # Errors
    ///
    /// * As [`Self::start`]
    pub fn output(&mut self) -> io::Result<Output> {
        Child::new(self.start(Defaults::Capture)?).wait_with_output()
    }

    /// Runs the child to its end, with the parent's streams unless configured.
    ///
    /// # Errors
    ///
    /// * As [`Self::start`]
    pub fn status(&mut self) -> io::Result<ExitStatus> {
        self.spawn()?.wait()
    }
}

/// A child process, as `std::process::Child`.
#[derive(Debug)]
pub struct Child {
    /// Its standard input, if piped.
    pub stdin: Option<ChildStdin>,
    /// Its standard output, if piped.
    pub stdout: Option<ChildStdout>,
    /// Its standard error, if piped.
    pub stderr: Option<ChildStderr>,
    /// `None` only while dropping.
    process: Option<HostChild>,
}

// Fallible and exclusive as `std`'s are.
#[allow(clippy::unnecessary_wraps, clippy::needless_pass_by_ref_mut)]
impl Child {
    fn new(mut process: HostChild) -> Self {
        Self {
            stdin: process.stdin.take().map(ChildStdin),
            stdout: process.stdout.take().map(ChildStdout),
            stderr: process.stderr.take().map(ChildStderr),
            process: Some(process),
        }
    }

    const fn process(&mut self) -> &mut HostChild {
        self.process
            .as_mut()
            .expect("the process is there until the child drops")
    }

    /// Its process id.
    ///
    /// # Panics
    ///
    /// * Never: the process is there until the child drops
    #[must_use]
    pub const fn id(&self) -> u32 {
        self.process
            .as_ref()
            .expect("the process is there until the child drops")
            .id()
    }

    /// Kills it. Nothing happens if it already exited.
    ///
    /// # Errors
    ///
    /// * Never in simulation
    pub fn kill(&mut self) -> io::Result<()> {
        self.process().kill();
        Ok(())
    }

    /// Closes its standard input, then waits for it to exit.
    ///
    /// # Errors
    ///
    /// * Never in simulation
    pub fn wait(&mut self) -> io::Result<ExitStatus> {
        drop(self.stdin.take());
        Ok(self.process().wait().into())
    }

    /// How it exited, or `None` while it runs.
    ///
    /// # Errors
    ///
    /// * Never in simulation
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        Ok(self.process().try_wait().map(Into::into))
    }

    /// Closes its standard input, reads its piped output to the end and waits for it to exit.
    ///
    /// # Errors
    ///
    /// * Never in simulation
    pub fn wait_with_output(mut self) -> io::Result<Output> {
        drop(self.stdin.take());
        let mut output = Output::default();
        let stdout = self
            .stdout
            .as_mut()
            .map(|pipe| (&mut pipe.0, &mut output.stdout));
        let stderr = self
            .stderr
            .as_mut()
            .map(|pipe| (&mut pipe.0, &mut output.stderr));
        host::read_all(stdout.into_iter().chain(stderr).collect());
        output.status = self.wait()?;
        Ok(output)
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        // As with `std`, nobody waits for it any more, so on Unix it stays a zombie once it
        // exits. Windows has none.
        if switchy_pty::simulator::personality().is_windows()
            && let Some(process) = self.process.take()
        {
            process.reap_later();
        }
    }
}

/// A child's standard input.
#[derive(Debug)]
pub struct ChildStdin(PipeWrite);

/// A child's standard output.
#[derive(Debug)]
pub struct ChildStdout(PipeRead);

/// A child's standard error.
#[derive(Debug)]
pub struct ChildStderr(PipeRead);

impl Write for ChildStdin {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Read for ChildStdout {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        Ok(self.0.read(buffer))
    }
}

impl Read for ChildStderr {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        Ok(self.0.read(buffer))
    }
}

impl From<ChildStdin> for Stdio {
    fn from(pipe: ChildStdin) -> Self {
        pipe.0.into()
    }
}

impl From<ChildStdout> for Stdio {
    fn from(pipe: ChildStdout) -> Self {
        pipe.0.into()
    }
}

impl From<ChildStderr> for Stdio {
    fn from(pipe: ChildStderr) -> Self {
        pipe.0.into()
    }
}

/// See [`crate::unix`].
pub mod unix {
    use std::ffi::OsStr;

    use super::{Command, ExitStatus};

    /// What a Unix command adds, as `std::os::unix::process::CommandExt`.
    pub trait CommandExt {
        /// Puts the child in process group `group` (0: one of its own).
        fn process_group(&mut self, group: i32) -> &mut Self;

        /// Sets what the child is told its name is, in place of the program.
        fn arg0(&mut self, arg: impl AsRef<OsStr>) -> &mut Self;

        /// Sets the user the child runs as. Processes have no users in simulation, so it changes
        /// nothing.
        fn uid(&mut self, id: u32) -> &mut Self;

        /// Sets the group of users the child runs as. It changes nothing in simulation, as
        /// [`Self::uid`].
        fn gid(&mut self, id: u32) -> &mut Self;
    }

    impl CommandExt for Command {
        fn process_group(&mut self, group: i32) -> &mut Self {
            self.set_process_group(group.unsigned_abs());
            self
        }

        fn arg0(&mut self, arg: impl AsRef<OsStr>) -> &mut Self {
            self.set_arg0(arg.as_ref());
            self
        }

        fn uid(&mut self, _id: u32) -> &mut Self {
            self
        }

        fn gid(&mut self, _id: u32) -> &mut Self {
            self
        }
    }

    /// What a Unix exit status adds, as `std::os::unix::process::ExitStatusExt`.
    pub trait ExitStatusExt {
        /// The signal that ended the process, if one did.
        fn signal(&self) -> Option<i32>;
    }

    impl ExitStatusExt for ExitStatus {
        fn signal(&self) -> Option<i32> {
            self.signal
        }
    }
}

/// See [`crate::windows`].
pub mod windows {
    use std::ffi::OsStr;

    use super::Command;

    /// What a Windows command adds, as `std::os::windows::process::CommandExt`.
    pub trait CommandExt {
        /// Sets the process creation flags. They choose consoles and priorities, which processes
        /// without a terminal do not have in simulation, so they change nothing.
        fn creation_flags(&mut self, flags: u32) -> &mut Self;

        /// Adds text to the command line without quoting it. A simulated program gets it as one
        /// argument: what a real one makes of a command line is its own matter.
        fn raw_arg(&mut self, text: impl AsRef<OsStr>) -> &mut Self;
    }

    impl CommandExt for Command {
        fn creation_flags(&mut self, _flags: u32) -> &mut Self {
            self
        }

        fn raw_arg(&mut self, text: impl AsRef<OsStr>) -> &mut Self {
            self.arg(text)
        }
    }
}
