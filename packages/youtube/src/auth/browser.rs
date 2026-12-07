//! Reading cookies from a local browser profile with yt-dlp
//! (`--cookies-from-browser`).
//!
//! yt-dlp extracts the cookies itself for extraction. The `InnerTube` client
//! needs them as a jar, so [`export_browser_cookies`] asks yt-dlp to write
//! them to a private temporary `cookies.txt` (`--cookies-from-browser B
//! --cookies FILE` without a URL: yt-dlp reads the browser, saves the jar on
//! exit, and complains about the missing URL; yt-dlp's FAQ exports cookies
//! the same way). Only for a server on the machine the browser is on.

use std::{ffi::OsString, sync::Arc, time::Duration};

use async_trait::async_trait;
use moosicbox_youtube_models::{auth::BrowserCookies, ytdlp::YtDlpProvisioning};
use thiserror::Error;

use super::BrowserCookieExporter;
use crate::extract::ytdlp::{YtDlpRunner, provision::YtDlpProvisioner, runner::RunError};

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
        Ok(contents) => Ok(contents),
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

/// Exports browser cookies with the yt-dlp a [`YtDlpProvisioner`] provides.
#[derive(Debug, Clone)]
pub struct YtDlpCookieExporter {
    provisioner: Arc<YtDlpProvisioner>,
    timeout: Duration,
}

impl YtDlpCookieExporter {
    /// An exporter running the yt-dlp `provisioner` provides, for at most
    /// [`DEFAULT_EXPORT_TIMEOUT`].
    #[must_use]
    pub const fn new(provisioner: Arc<YtDlpProvisioner>) -> Self {
        Self {
            provisioner,
            timeout: DEFAULT_EXPORT_TIMEOUT,
        }
    }

    /// This exporter with another timeout.
    #[must_use]
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }
}

#[async_trait]
impl BrowserCookieExporter for YtDlpCookieExporter {
    async fn export(
        &self,
        browser: &BrowserCookies,
        provisioning: &YtDlpProvisioning,
    ) -> Result<String, String> {
        let runner = self.provisioner.runner(provisioning);
        export_browser_cookies(&*runner, browser, self.timeout)
            .await
            .map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use pretty_assertions::assert_eq;

    use super::*;
    use crate::extract::ytdlp::runner::YtDlpOutput;

    /// Writes `jar` (if any) to the `--cookies` path and answers `stderr`.
    struct FakeRunner {
        jar: Option<&'static str>,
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
                stdout: vec![],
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
            stderr: "Extracting cookies from firefox\nyt-dlp: error: You must provide at least one URL.\n",
            args: Mutex::default(),
        };
        let browser = "firefox+kwallet:default".parse().unwrap();

        let contents = export_browser_cookies(&runner, &browser, DEFAULT_EXPORT_TIMEOUT)
            .await
            .unwrap();
        assert_eq!(contents, JAR);

        let args = runner.args.lock().unwrap().clone();
        assert_eq!(
            args[..4],
            [
                OsString::from("--ignore-config"),
                "--cookies-from-browser".into(),
                "firefox+KWALLET:default".into(),
                "--cookies".into(),
            ]
        );
        // No URL, and the temporary jar is gone
        assert_eq!(args.len(), 5);
        assert!(!std::path::Path::new(&args[4]).exists());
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
