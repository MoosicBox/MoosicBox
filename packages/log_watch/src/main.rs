#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::backtrace::BacktraceStatus;
use std::fmt;
use std::path::PathBuf;

use clap::Parser;

#[derive(Debug, Parser)]
#[command(name = "moosicbox-log-watch")]
#[command(about = "Interactive MoosicBox log watcher")]
struct Cli {
    #[arg(
        long,
        env = "MOOSICBOX_LOG_WATCH_TITLE",
        default_value = "MoosicBox Log Watch"
    )]
    title: String,

    #[arg(long, env = "MOOSICBOX_LOG_DIR")]
    log_dir: Option<PathBuf>,

    #[arg(
        long,
        env = "MOOSICBOX_LOG_FILE_PREFIX",
        default_value = "moosicbox_server.log"
    )]
    log_file_prefix: String,

    #[arg(long, env = "MOOSICBOX_LOG_WATCH_LINES")]
    lines: Option<usize>,

    #[arg(long, env = "MOOSICBOX_LOG_WATCH_SINCE")]
    since: Option<String>,

    #[arg(long, env = "MOOSICBOX_LOG_WATCH_PROFILE")]
    profile: Option<String>,

    #[arg(long = "include")]
    include: Vec<String>,

    #[arg(long = "include-i")]
    include_i: Vec<String>,

    #[arg(long = "exclude")]
    exclude: Vec<String>,

    #[arg(long = "exclude-i")]
    exclude_i: Vec<String>,

    #[arg(long, env = "MOOSICBOX_LOG_WATCH_STATE_FILE")]
    state_file: Option<PathBuf>,
}

fn default_paths() -> moosicbox_log_runtime::LogRuntimePaths {
    moosicbox_log_runtime::resolve_paths(&moosicbox_log_runtime::LogRuntimePathsConfig {
        app_name: "moosicbox",
        state_dir_env: "MOOSICBOX_STATE_DIR",
        log_dir_env: "MOOSICBOX_LOG_DIR",
    })
}

fn main() -> Result<(), Report> {
    let cli = Cli::parse();
    let paths = default_paths();
    let log_dir = cli.log_dir.unwrap_or(paths.log_dir);
    let state_file = cli
        .state_file
        .or_else(|| Some(paths.state_dir.join("log_watch_state.json")));

    moosicbox_log_watch::run_watch(moosicbox_log_watch::WatchRunConfig {
        title: cli.title,
        source: None,
        input_format: moosicbox_log_watch::WatchInputFormat::PlainText,
        log_dir,
        log_file_prefix: cli.log_file_prefix,
        lines: cli.lines,
        since: cli.since,
        profile: cli.profile,
        include: cli.include,
        include_i: cli.include_i,
        exclude: cli.exclude,
        exclude_i: cli.exclude_i,
        state_file,
    })?;
    Ok(())
}

/// A failure as `main` reports it: `Error: ` (printed by the runtime), the message, then each
/// cause beneath it, numbered when there are several, then where it was created when a backtrace
/// was captured.
struct Report(Box<dyn std::error::Error>);

impl<E: std::error::Error + 'static> From<E> for Report {
    fn from(error: E) -> Self {
        Self(Box::new(error))
    }
}

impl fmt::Debug for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)?;
        let Some(first) = self.0.source() else {
            return self.write_backtrace(f);
        };
        f.write_str("\n\nCaused by:")?;
        let numbered = first.source().is_some();
        let continuation = if numbered { "\n       " } else { "\n    " };
        let causes = std::iter::successors(Some(first), |cause| cause.source());
        for (number, cause) in causes.enumerate() {
            if numbered {
                write!(f, "\n{number: >5}: ")?;
            } else {
                f.write_str("\n    ")?;
            }
            f.write_str(&cause.to_string().replace('\n', continuation))?;
        }
        self.write_backtrace(f)
    }
}

impl Report {
    fn write_backtrace(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Some(backtrace) = self
            .0
            .downcast_ref::<moosicbox_log_watch::Error>()
            .map(moosicbox_log_watch::Error::backtrace)
            .filter(|backtrace| backtrace.status() == BacktraceStatus::Captured)
        else {
            return Ok(());
        };
        let mut backtrace = backtrace.to_string();
        f.write_str("\n\n")?;
        if backtrace.starts_with("stack backtrace:") {
            // Capitalized to match "Caused by:".
            backtrace.replace_range(0..1, "S");
        } else {
            f.write_str("Stack backtrace:\n")?;
        }
        f.write_str(backtrace.trim_end())
    }
}

#[cfg(test)]
mod tests {
    use std::fmt;

    /// An error with an optional cause, to build chains of any depth.
    #[derive(Debug)]
    struct Link(&'static str, Option<Box<Self>>);

    impl fmt::Display for Link {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }

    impl std::error::Error for Link {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.1.as_deref().map(|link| link as _)
        }
    }

    fn chain(links: &[&'static str]) -> Link {
        links
            .iter()
            .rev()
            .fold(None, |cause, message| {
                Some(Link(message, cause.map(Box::new)))
            })
            .unwrap()
    }

    /// What `main` prints after `Error: ` when it fails, pinned before the error type changed.
    fn report(links: &[&'static str]) -> String {
        format!("{:?}", super::Report::from(chain(links)))
    }

    #[test]
    fn failures_report_the_message_then_each_cause() {
        assert_eq!(report(&["alone"]), "alone");
        assert_eq!(report(&["outer", "root"]), "outer\n\nCaused by:\n    root");
        assert_eq!(
            report(&["outer", "middle", "root"]),
            "outer\n\nCaused by:\n    0: middle\n    1: root"
        );
        assert_eq!(
            report(&["outer\nline", "cause\nline"]),
            "outer\nline\n\nCaused by:\n    cause\n    line"
        );
        assert_eq!(
            report(&["outer", "middle\nline", "root"]),
            "outer\n\nCaused by:\n    0: middle\n       line\n    1: root"
        );
    }
}
