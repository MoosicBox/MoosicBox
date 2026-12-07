//! Reading cookies from a local browser profile with yt-dlp
//! (`--cookies-from-browser`).
//!
//! yt-dlp extracts the cookies itself for extraction. The `InnerTube` client
//! needs them as a jar, so [`export_browser_cookies`] asks yt-dlp to write
//! them to a private temporary `cookies.txt` (`--cookies-from-browser B
//! --cookies FILE` without a URL: yt-dlp reads the browser, saves the jar on
//! exit, and complains about the missing URL; yt-dlp's FAQ exports cookies
//! the same way). Only for the machine the browser is on.
//!
//! [`export_browser_cookies_report`] also says what yt-dlp noticed on the
//! way (cookies it couldn't decrypt, a keyring without the key), which
//! browser detection (`crate::detect`) turns into why a browser can't be
//! read.

use std::{ffi::OsString, time::Duration};

use moosicbox_youtube_models::auth::BrowserCookies;
use thiserror::Error;

use super::{YtDlpRunner, runner::RunError};

/// How long an export may take: reading a browser's cookie database (and a
/// keyring) is local, but a keyring may ask for a password.
pub const DEFAULT_EXPORT_TIMEOUT: Duration = Duration::from_secs(60);

/// Why a browser's cookies couldn't be exported. Never carries a cookie.
#[derive(Debug, Error)]
pub enum BrowserCookiesError {
    /// yt-dlp couldn't run
    #[error(transparent)]
    Run(#[from] RunError),
    /// The temporary jar couldn't be made or read
    #[error("Couldn't {action} the temporary cookie file: {source}")]
    Io {
        /// What was being done
        action: &'static str,
        /// The error
        source: std::io::Error,
    },
    /// yt-dlp couldn't read the browser (no such browser or profile, a
    /// locked keyring, ...)
    #[error("yt-dlp couldn't read cookies from {browser}: {message}")]
    Failed {
        /// The browser profile
        browser: String,
        /// yt-dlp's error
        message: String,
    },
}

/// A browser's cookies as yt-dlp exported them, and what it noticed on the
/// way. `Debug` never prints the jar.
#[derive(Clone, PartialEq, Eq)]
pub struct BrowserExport {
    /// The Netscape `cookies.txt` jar (it may have no cookies)
    pub jar: String,
    /// How many cookies yt-dlp couldn't decrypt ("(N could not be
    /// decrypted)")
    pub undecryptable: u32,
    /// yt-dlp's warnings and errors about reading the browser, without the
    /// `WARNING: `/`ERROR: ` prefix (never a cookie: yt-dlp doesn't print
    /// any)
    pub warnings: Vec<String>,
}

impl std::fmt::Debug for BrowserExport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrowserExport")
            .field("jar_bytes", &self.jar.len())
            .field("undecryptable", &self.undecryptable)
            .field("warnings", &self.warnings)
            .finish()
    }
}

/// yt-dlp's error from its standard error: the last `ERROR:` or
/// `yt-dlp: error:` line.
fn yt_dlp_error(stderr: &str) -> Option<String> {
    stderr
        .lines()
        .rev()
        .find_map(|line| {
            line.strip_prefix("ERROR: ")
                .or_else(|| line.strip_prefix("yt-dlp: error: "))
        })
        .map(|message| message.trim().to_string())
}

/// What yt-dlp said about reading a browser: the count of cookies it
/// couldn't decrypt (from its "Extracted N cookies from B (M could not be
/// decrypted)" line, on standard output), and its warnings and errors other
/// than the missing URL and its own nags (on standard error).
fn diagnostics(stdout: &str, stderr: &str) -> (u32, Vec<String>) {
    let undecryptable = stdout
        .lines()
        .chain(stderr.lines())
        .filter_map(|line| line.strip_prefix("Extracted "))
        .filter_map(|line| {
            line.split_once(" (")?
                .1
                .split_once(" could not be decrypted)")
        })
        .filter_map(|(count, _)| count.trim().parse::<u32>().ok())
        .sum();
    let warnings = stderr
        .lines()
        .filter_map(|line| {
            line.strip_prefix("WARNING: ")
                .or_else(|| line.strip_prefix("ERROR: "))
        })
        .map(str::trim)
        .filter(|line| {
            !line.is_empty()
                && !line.starts_with("Your yt-dlp version")
                && !line.starts_with("Long argument string detected")
        })
        .map(ToString::to_string)
        .collect();
    (undecryptable, warnings)
}

/// Exports the cookies yt-dlp (through `runner`) reads from `browser` as a
/// Netscape `cookies.txt` jar.
///
/// # Errors
///
/// * [`BrowserCookiesError::Run`] if yt-dlp isn't installed, can't start, or
///   runs past `timeout`
/// * [`BrowserCookiesError::Failed`] if it reads no cookies from the browser
/// * [`BrowserCookiesError::Io`] if the temporary file can't be made or read
pub async fn export_browser_cookies(
    runner: &dyn YtDlpRunner,
    browser: &BrowserCookies,
    timeout: Duration,
) -> Result<String, BrowserCookiesError> {
    Ok(export_browser_cookies_report(runner, browser, timeout)
        .await?
        .jar)
}

/// [`export_browser_cookies`], with what yt-dlp noticed on the way: the
/// cookies it couldn't decrypt and its warnings.
///
/// # Errors
///
/// * [`BrowserCookiesError::Run`] if yt-dlp isn't installed, can't start, or
///   runs past `timeout`
/// * [`BrowserCookiesError::Failed`] if it reads no cookies from the browser
/// * [`BrowserCookiesError::Io`] if the temporary file can't be made or read
pub async fn export_browser_cookies_report(
    runner: &dyn YtDlpRunner,
    browser: &BrowserCookies,
    timeout: Duration,
) -> Result<BrowserExport, BrowserCookiesError> {
    // A private directory (0700 on Unix), removed when this returns
    let dir = tempfile::Builder::new()
        .prefix("moosicbox-youtube-browser-cookies-")
        .tempdir()
        .map_err(|source| BrowserCookiesError::Io {
            action: "create",
            source,
        })?;
    let jar = dir.path().join("cookies.txt");
    let args: Vec<OsString> = vec![
        "--ignore-config".into(),
        "--no-update".into(),
        "--cookies-from-browser".into(),
        browser.to_string().into(),
        "--cookies".into(),
        jar.clone().into_os_string(),
    ];

    let output = runner.run(&args, timeout).await?;
    let failed = |message: String| BrowserCookiesError::Failed {
        browser: browser.to_string(),
        message,
    };
    match std::fs::read_to_string(&jar) {
        Ok(contents) => {
            let (undecryptable, warnings) =
                diagnostics(&String::from_utf8_lossy(&output.stdout), &output.stderr);
            Ok(BrowserExport {
                jar: contents,
                undecryptable,
                warnings,
            })
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(failed(yt_dlp_error(&output.stderr).unwrap_or_else(|| {
                format!(
                    "it exited with {:?} without writing cookies",
                    output.exit_code
                )
            })))
        }
        Err(source) => Err(BrowserCookiesError::Io {
            action: "read",
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use pretty_assertions::assert_eq;

    use super::*;
    use crate::extract::ytdlp::runner::YtDlpOutput;

    /// Writes `jar` (if any) to the `--cookies` path and answers `stderr`.
    struct FakeRunner {
        jar: Option<&'static str>,
        stdout: &'static str,
        stderr: &'static str,
        args: Mutex<Vec<OsString>>,
    }

    #[async_trait]
    impl YtDlpRunner for FakeRunner {
        fn program(&self) -> String {
            "fake-yt-dlp".into()
        }

        async fn run(
            &self,
            args: &[OsString],
            _timeout: Duration,
        ) -> Result<YtDlpOutput, RunError> {
            *self.args.lock().unwrap() = args.to_vec();
            if let Some(jar) = self.jar {
                let path = args
                    .iter()
                    .position(|arg| arg == "--cookies")
                    .map(|index| &args[index + 1])
                    .unwrap();
                std::fs::write(path, jar).unwrap();
            }
            Ok(YtDlpOutput {
                exit_code: Some(2),
                stdout: self.stdout.as_bytes().to_vec(),
                stderr: self.stderr.to_string(),
            })
        }
    }

    const JAR: &str =
        "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tx\n";

    #[test_log::test(switchy_async::test)]
    async fn the_jar_yt_dlp_writes_is_returned_and_removed() {
        let runner = FakeRunner {
            jar: Some(JAR),
            stdout: "Extracting cookies from firefox\nExtracted 1 cookies from firefox\n",
            stderr: "yt-dlp: error: You must provide at least one URL.\n",
            args: Mutex::default(),
        };
        let browser = "firefox+kwallet:default".parse().unwrap();

        let export = export_browser_cookies_report(&runner, &browser, DEFAULT_EXPORT_TIMEOUT)
            .await
            .unwrap();
        assert_eq!(export.jar, JAR);
        assert_eq!(export.undecryptable, 0);
        assert_eq!(export.warnings, Vec::<String>::new());
        assert!(!format!("{export:?}").contains("SAPISID"));

        let args = runner.args.lock().unwrap().clone();
        assert_eq!(
            args[..5],
            [
                OsString::from("--ignore-config"),
                "--no-update".into(),
                "--cookies-from-browser".into(),
                "firefox+KWALLET:default".into(),
                "--cookies".into(),
            ]
        );
        // No URL, and the temporary jar is gone
        assert_eq!(args.len(), 6);
        assert!(!std::path::Path::new(&args[5]).exists());

        assert_eq!(
            export_browser_cookies(&runner, &browser, DEFAULT_EXPORT_TIMEOUT)
                .await
                .unwrap(),
            JAR
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn undecryptable_cookies_and_warnings_are_reported() {
        let runner = FakeRunner {
            jar: Some("# Netscape HTTP Cookie File\n"),
            // As yt-dlp 2026.11.23 prints it: info on standard output,
            // warnings and errors on standard error
            stdout: "Extracting cookies from edge\n\
                     Extracted 0 cookies from edge (96 could not be decrypted)\n",
            stderr: "WARNING: Your yt-dlp version (2026.06.09) is older than 90 days!\n\
                     WARNING: Long argument string detected. Use -- to separate parameters and URLs, like this:\n\
                     WARNING: cannot decrypt v11 cookies: no key found\n\
                     yt-dlp: error: You must provide at least one URL.\n",
            args: Mutex::default(),
        };
        let export =
            export_browser_cookies_report(&runner, &BrowserCookies::new("edge"), Duration::ZERO)
                .await
                .unwrap();
        assert_eq!(export.undecryptable, 96);
        assert_eq!(
            export.warnings,
            vec!["cannot decrypt v11 cookies: no key found".to_string()]
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn yt_dlp_errors_are_reported() {
        for (stderr, expected) in [
            (
                "Extracting cookies from firefox\nERROR: could not find firefox cookies database in '/x'\n",
                "could not find firefox cookies database in '/x'",
            ),
            (
                "yt-dlp: error: unsupported browser specified for cookies: \"x\"\n",
                "unsupported browser specified for cookies: \"x\"",
            ),
            ("", "it exited with Some(2) without writing cookies"),
        ] {
            let runner = FakeRunner {
                jar: None,
                stdout: "",
                stderr,
                args: Mutex::default(),
            };
            let error = export_browser_cookies(
                &runner,
                &BrowserCookies::new("firefox"),
                DEFAULT_EXPORT_TIMEOUT,
            )
            .await
            .unwrap_err();
            assert!(
                matches!(&error, BrowserCookiesError::Failed { message, .. } if message == expected),
                "{error:?}"
            );
            assert!(error.to_string().contains("firefox"));
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn a_missing_yt_dlp_is_a_run_error() {
        let runner =
            crate::extract::ytdlp::ProcessYtDlpRunner::new("/nonexistent/moosicbox-test-yt-dlp");
        let error = export_browser_cookies(
            &runner,
            &BrowserCookies::new("firefox"),
            DEFAULT_EXPORT_TIMEOUT,
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                error,
                BrowserCookiesError::Run(RunError::NotInstalled { .. })
            ),
            "{error:?}"
        );
    }
}
