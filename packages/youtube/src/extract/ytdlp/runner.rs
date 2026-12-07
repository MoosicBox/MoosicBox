//! Running yt-dlp: the [`YtDlpRunner`] seam, and [`ProcessYtDlpRunner`],
//! which runs the real program.

use std::{ffi::OsString, io, path::PathBuf, process::Stdio, time::Duration};

use async_trait::async_trait;
use switchy_async::io::{AsyncRead, AsyncReadExt as _};
use thiserror::Error;

/// What a finished yt-dlp run left.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct YtDlpOutput {
    /// The exit code (`None` when a signal ended it)
    pub exit_code: Option<i32>,
    /// Everything written to standard output
    pub stdout: Vec<u8>,
    /// Everything written to standard error
    pub stderr: String,
}

impl YtDlpOutput {
    /// Whether the run succeeded (exit code 0).
    #[must_use]
    pub const fn success(&self) -> bool {
        matches!(self.exit_code, Some(0))
    }
}

/// Why yt-dlp didn't run to completion.
#[derive(Debug, Error)]
pub enum RunError {
    /// The program doesn't exist
    #[error("'{program}' was not found")]
    NotInstalled {
        /// The program that was run
        program: String,
    },
    /// The program couldn't be started or read
    #[error("'{program}' couldn't run: {source}")]
    Io {
        /// The program that was run
        program: String,
        /// What failed
        #[source]
        source: io::Error,
    },
    /// The run took longer than allowed, and was killed
    #[error("'{program}' ran longer than {}s", timeout.as_secs_f64())]
    Timeout {
        /// The program that was run
        program: String,
        /// The time allowed
        timeout: Duration,
    },
}

/// Runs yt-dlp. Tests replace it with a fake answering from fixtures.
#[async_trait]
pub trait YtDlpRunner: Send + Sync {
    /// The program the runner runs, for messages.
    fn program(&self) -> String;

    /// Runs yt-dlp with `args`, killing it after `timeout`.
    ///
    /// # Errors
    ///
    /// * [`RunError::NotInstalled`] if the program doesn't exist
    /// * [`RunError::Io`] if it couldn't be started or its output read
    /// * [`RunError::Timeout`] if it ran longer than `timeout`
    async fn run(&self, args: &[OsString], timeout: Duration) -> Result<YtDlpOutput, RunError>;
}

/// Runs the yt-dlp program at a path (or found on the `PATH`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessYtDlpRunner {
    program: PathBuf,
}

impl ProcessYtDlpRunner {
    /// A runner for `program`: a path, or a name looked up on the `PATH`.
    #[must_use]
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    /// A runner for `yt-dlp` on the `PATH`.
    #[must_use]
    pub fn system() -> Self {
        Self::new(super::SYSTEM_PROGRAM)
    }
}

/// How many times a program that is still open for writing is tried again
/// (see [`ProcessYtDlpRunner::spawn`]).
const BUSY_RETRIES: u32 = 10;

/// How long to wait before each of those tries.
const BUSY_RETRY_DELAY: Duration = Duration::from_millis(20);

impl ProcessYtDlpRunner {
    /// Starts the program with `args`.
    ///
    /// A program just written (a managed yt-dlp installed or updated a moment
    /// ago) can briefly be "busy": a process forked elsewhere in this one while
    /// the file was open for writing holds that file descriptor until it execs.
    /// Starting it then fails with `ExecutableFileBusy`, so it is tried again a
    /// few times before giving up.
    ///
    /// # Errors
    ///
    /// * If the program can't be started, or is still busy after the retries
    async fn spawn(&self, args: &[OsString]) -> io::Result<switchy_async::process::Child> {
        let mut retries = 0;
        loop {
            match switchy_async::process::Command::new(&self.program)
                .args(args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
            {
                Err(error)
                    if error.kind() == io::ErrorKind::ExecutableFileBusy
                        && retries < BUSY_RETRIES =>
                {
                    retries += 1;
                    log::debug!(
                        "spawn: '{}' is busy, trying again ({retries}/{BUSY_RETRIES})",
                        self.program.display()
                    );
                    switchy_async::time::sleep(BUSY_RETRY_DELAY).await;
                }
                result => return result,
            }
        }
    }
}

#[async_trait]
impl YtDlpRunner for ProcessYtDlpRunner {
    fn program(&self) -> String {
        self.program.display().to_string()
    }

    async fn run(&self, args: &[OsString], timeout: Duration) -> Result<YtDlpOutput, RunError> {
        let program = self.program();
        let io_error = |source: io::Error| {
            if source.kind() == io::ErrorKind::NotFound {
                RunError::NotInstalled {
                    program: program.clone(),
                }
            } else {
                RunError::Io {
                    program: program.clone(),
                    source,
                }
            }
        };

        let mut child = self.spawn(args).await.map_err(io_error)?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let finished = switchy_async::time::timeout(timeout, async {
            let (status, stdout, stderr) =
                switchy_async::futures::join!(child.wait(), read_all(stdout), read_all(stderr));
            Ok::<_, io::Error>((status?, stdout?, stderr?))
        })
        .await;

        match finished {
            Ok(Ok((status, stdout, stderr))) => Ok(YtDlpOutput {
                exit_code: status.code(),
                stdout,
                stderr: String::from_utf8_lossy(&stderr).into_owned(),
            }),
            Ok(Err(source)) => Err(RunError::Io { program, source }),
            Err(_) => {
                if let Err(error) = child.kill().await {
                    log::warn!("run: failed to kill timed-out '{program}': {error}");
                }
                Err(RunError::Timeout { program, timeout })
            }
        }
    }
}

/// Everything `pipe` yields (nothing for no pipe).
async fn read_all(pipe: Option<impl AsyncRead + Unpin>) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes).await?;
    }
    Ok(bytes)
}
