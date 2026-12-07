//! The yt-dlp [`StreamExtractor`] backend.
//!
//! [`YtDlpExtractor`] runs
//! `yt-dlp -J --no-playlist [--no-warnings] --ignore-config [cookies]
//! [--extractor-args …] -- https://www.youtube.com/watch?v=<id>` through a
//! [`YtDlpRunner`] (the real process, or a fake in tests), with a timeout and
//! a bound on concurrent runs, and reads the JSON it prints ([`json`]) or
//! classifies the error it reports ([`classify`]).
//!
//! * Cookies: a pasted jar or a cookie file is copied into a private
//!   temporary file for each run, which is removed when the run ends however
//!   it ends. yt-dlp rewrites it with the cookies `YouTube` rotated: the
//!   rewritten jar is read back first ([`YtDlpExtractor::extract_reporting`]).
//!   A browser profile is passed as `--cookies-from-browser`. Runs with
//!   cookies keep yt-dlp's warnings, which say when the cookies no longer
//!   sign in ([`classify::cookies_rejected`]).
//! * PO token: a static token goes in `youtube:po_token` (a bare token is
//!   applied to the `web.gvs` context), and a provider URL configures the
//!   bgutil HTTP provider plugin (`youtubepot-bgutilhttp:base_url`).
//! * Player clients go in `youtube:player_client`.
//!
//! [`provision`] finds or installs the binary ([`provision::YtDlpProvisioner`]:
//! the `PATH`, an explicit path, or a managed, checksum-verified, and
//! auto-updated release download), and [`runtime`] asks it which
//! JavaScript runtimes it can use. With the `db` feature,
//! [`ProfileYtDlpExtractor`] runs the yt-dlp a profile's settings name, kept
//! in step with them.

use std::{ffi::OsString, io::Write as _, path::Path, sync::Arc, time::Duration};

use async_trait::async_trait;
use moosicbox_youtube_models::{
    auth::{CookieSource, PoTokenConfig},
    config::ExtractionConfig,
    extract::{ExtractedVideo, ExtractorStatus},
};
use switchy_async::sync::Semaphore;
use tempfile::NamedTempFile;

use super::{CookieReport, ExtractContext, ExtractError, StreamExtractor, is_video_id};
use crate::innertube::auth::CookieJar;

pub mod classify;
pub mod cookies;
pub mod json;
#[cfg(feature = "db")]
pub mod profile;
pub mod provision;
pub mod runner;
pub mod runtime;

#[cfg(feature = "db")]
pub use profile::ProfileYtDlpExtractor;
pub use runner::{ProcessYtDlpRunner, RunError, YtDlpOutput, YtDlpRunner};

/// The program name looked up on the `PATH`.
pub const SYSTEM_PROGRAM: &str = "yt-dlp";

/// The extractor's name.
pub const NAME: &str = "yt-dlp";

/// How long `yt-dlp --version` may take.
pub const VERSION_TIMEOUT: Duration = Duration::from_secs(15);

/// The URL yt-dlp is given for a video id.
#[must_use]
pub fn watch_url(video_id: &str) -> String {
    format!("https://www.youtube.com/watch?v={video_id}")
}

/// How a run passes cookies to yt-dlp.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CookieArg<'a> {
    /// No cookies
    None,
    /// A Netscape cookie file (`--cookies`)
    File(&'a Path),
    /// A browser profile (`--cookies-from-browser`)
    Browser(&'a str),
}

/// The arguments that extract `video_id` with `context`'s PO token and
/// player clients, and `cookies`.
///
/// # Errors
///
/// * [`ExtractError::InvalidVideoId`] if `video_id` isn't a `YouTube` id
/// * [`ExtractError::InvalidSetting`] if a player client or the PO token has
///   characters that would break yt-dlp's `--extractor-args` syntax
pub fn extract_args(
    video_id: &str,
    context: &ExtractContext,
    cookies: CookieArg<'_>,
) -> Result<Vec<OsString>, ExtractError> {
    if !is_video_id(video_id) {
        return Err(ExtractError::InvalidVideoId(video_id.to_string()));
    }

    let mut args: Vec<OsString> = vec!["-J".into(), "--no-playlist".into()];
    // With cookies, yt-dlp warns when they no longer sign in.
    if cookies == CookieArg::None {
        args.push("--no-warnings".into());
    }
    args.push("--ignore-config".into());

    match cookies {
        CookieArg::None => {}
        CookieArg::File(path) => {
            args.push("--cookies".into());
            args.push(path.into());
        }
        CookieArg::Browser(browser) => {
            args.push("--cookies-from-browser".into());
            args.push(browser.into());
        }
    }

    let mut youtube = vec![];
    if !context.player_clients.is_empty() {
        for client in &context.player_clients {
            // `-name` excludes a client
            let name = client.strip_prefix('-').unwrap_or(client);
            let valid = !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
            if !valid {
                return Err(ExtractError::InvalidSetting(format!(
                    "'{client}' is not a yt-dlp player client"
                )));
            }
        }
        youtube.push(format!(
            "player_client={}",
            context.player_clients.join(",")
        ));
    }
    let mut provider = None;
    context
        .po_token
        .check()
        .map_err(|error| ExtractError::InvalidSetting(error.0.to_string()))?;
    match &context.po_token {
        PoTokenConfig::None => {}
        PoTokenConfig::Static(token) => {
            if has_po_token_context(token) {
                youtube.push(format!("po_token={token}"));
            } else {
                youtube.push(format!("po_token=web.gvs+{token}"));
            }
        }
        PoTokenConfig::ProviderUrl(url) => {
            provider = Some(format!("youtubepot-bgutilhttp:base_url={url}"));
        }
    }
    if !youtube.is_empty() {
        args.push("--extractor-args".into());
        args.push(format!("youtube:{}", youtube.join(";")).into());
    }
    if let Some(provider) = provider {
        args.push("--extractor-args".into());
        args.push(provider.into());
    }

    args.push("--".into());
    args.push(watch_url(video_id).into());
    Ok(args)
}

/// Whether a static PO token already names its `CLIENT.CONTEXT+` (yt-dlp's
/// `po_token` form, e.g. `mweb.gvs+TOKEN`). A bare token may itself contain
/// `+` (standard base64), so only a `client.context` prefix counts.
fn has_po_token_context(token: &str) -> bool {
    let is_name = |name: &str| {
        !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    };
    token
        .split_once('+')
        .and_then(|(prefix, rest)| (!rest.is_empty()).then_some(prefix))
        .and_then(|prefix| prefix.split_once('.'))
        .is_some_and(|(client, context)| is_name(client) && is_name(context))
}

/// The cookies of one run: a private temporary file, removed when this is
/// dropped, or a browser profile.
#[derive(Debug)]
enum RunCookies {
    None,
    File(NamedTempFile),
    Browser(String),
}

impl RunCookies {
    /// Prepares `source` for one run.
    ///
    /// # Errors
    ///
    /// * [`ExtractError::Cookies`] if a cookie file can't be read, or the
    ///   temporary file can't be written
    fn prepare(source: Option<&CookieSource>) -> Result<Self, ExtractError> {
        let contents = match source {
            None => return Ok(Self::None),
            Some(CookieSource::Browser { browser }) => {
                return Ok(Self::Browser(browser.to_string()));
            }
            Some(CookieSource::Netscape { contents }) => contents.clone(),
            Some(CookieSource::File { path }) => {
                std::fs::read_to_string(path).map_err(|error| {
                    ExtractError::Cookies(format!(
                        "couldn't read the cookie file {}: {error}",
                        path.display()
                    ))
                })?
            }
        };

        let write = || -> std::io::Result<NamedTempFile> {
            // Created readable by this user only (0600 on Unix).
            let mut file = tempfile::Builder::new()
                .prefix("moosicbox-youtube-cookies-")
                .suffix(".txt")
                .tempfile()?;
            file.write_all(contents.as_bytes())?;
            file.flush()?;
            Ok(file)
        };
        write().map(Self::File).map_err(|error| {
            ExtractError::Cookies(format!("couldn't write the temporary cookie file: {error}"))
        })
    }

    fn arg(&self) -> CookieArg<'_> {
        match self {
            Self::None => CookieArg::None,
            Self::File(file) => CookieArg::File(file.path()),
            Self::Browser(browser) => CookieArg::Browser(browser),
        }
    }

    /// The jar as yt-dlp left the file, if this run had one and it still
    /// parses.
    fn rewritten(&self) -> Option<CookieJar> {
        let Self::File(file) = self else {
            return None;
        };
        let contents = std::fs::read_to_string(file.path())
            .map_err(|e| log::debug!("extract: couldn't read the rewritten cookie file: {e}"))
            .ok()?;
        CookieJar::parse(&contents)
            .map_err(|e| log::debug!("extract: yt-dlp left an unreadable cookie file: {e}"))
            .ok()
    }
}

/// Extracts streams by running yt-dlp.
pub struct YtDlpExtractor {
    runner: Arc<dyn YtDlpRunner>,
    timeout: Duration,
    permits: Semaphore,
    max_concurrent: usize,
}

impl std::fmt::Debug for YtDlpExtractor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YtDlpExtractor")
            .field("program", &self.runner.program())
            .field("timeout", &self.timeout)
            .field("max_concurrent", &self.max_concurrent)
            .finish_non_exhaustive()
    }
}

impl YtDlpExtractor {
    /// An extractor running `runner`, with the default timeout and
    /// concurrency (`DEFAULT_EXTRACT_TIMEOUT`, `DEFAULT_MAX_CONCURRENT_EXTRACTIONS`).
    #[must_use]
    pub fn new(runner: Arc<dyn YtDlpRunner>) -> Self {
        Self::with_config(
            runner,
            &ExtractionConfig {
                timeout: moosicbox_youtube_models::config::DEFAULT_EXTRACT_TIMEOUT,
                max_concurrent:
                    moosicbox_youtube_models::config::DEFAULT_MAX_CONCURRENT_EXTRACTIONS,
                player_clients: vec![],
            },
        )
    }

    /// An extractor running `runner` with `config`'s timeout and concurrency
    /// bound (at least one run at a time).
    #[must_use]
    pub fn with_config(runner: Arc<dyn YtDlpRunner>, config: &ExtractionConfig) -> Self {
        let max_concurrent = usize::try_from(config.max_concurrent)
            .unwrap_or(usize::MAX)
            .clamp(1, Semaphore::MAX_PERMITS);
        Self {
            runner,
            timeout: config.timeout,
            permits: Semaphore::new(max_concurrent),
            max_concurrent,
        }
    }

    /// How long one run may take.
    #[must_use]
    pub const fn timeout(&self) -> Duration {
        self.timeout
    }

    /// How many runs may happen at once.
    #[must_use]
    pub const fn max_concurrent(&self) -> usize {
        self.max_concurrent
    }

    fn run_error(error: RunError) -> ExtractError {
        match error {
            RunError::NotInstalled { program } => ExtractError::NotInstalled { program },
            RunError::Io { program, source } => {
                ExtractError::Spawn(format!("'{program}': {source}"))
            }
            RunError::Timeout { timeout, .. } => ExtractError::Timeout { after: timeout },
        }
    }
}

#[async_trait]
impl StreamExtractor for YtDlpExtractor {
    fn name(&self) -> &'static str {
        NAME
    }

    async fn status(&self) -> ExtractorStatus {
        let mut status = ExtractorStatus {
            name: NAME.to_string(),
            ..ExtractorStatus::default()
        };
        match self
            .runner
            .run(&[OsString::from("--version")], VERSION_TIMEOUT)
            .await
        {
            Ok(output) if output.success() => {
                let stdout = String::from_utf8_lossy(&output.stdout);
                let version = stdout.lines().next().unwrap_or_default().trim();
                status.available = true;
                status.version = (!version.is_empty()).then(|| version.to_string());
                status.js_runtimes = runtime::probe(self.runner.as_ref()).await;
                if status.js_runtimes.as_ref().is_some_and(Vec::is_empty) {
                    status.error = Some(runtime::MISSING_MESSAGE.to_string());
                }
            }
            Ok(output) => {
                let message = output.stderr.trim();
                status.error = Some(format!(
                    "'{} --version' failed{}{}",
                    self.runner.program(),
                    output
                        .exit_code
                        .map(|code| format!(" (exit code {code})"))
                        .unwrap_or_default(),
                    if message.is_empty() {
                        String::new()
                    } else {
                        format!(": {message}")
                    },
                ));
            }
            Err(error) => status.error = Some(Self::run_error(error).to_string()),
        }
        status
    }

    async fn extract(
        &self,
        video_id: &str,
        context: &ExtractContext,
    ) -> Result<ExtractedVideo, ExtractError> {
        self.extract_reporting(video_id, context).await.0
    }
}

impl YtDlpExtractor {
    /// Extracts `video_id` like [`StreamExtractor::extract`], and also
    /// answers what the run did with its cookies: the jar yt-dlp rewrote
    /// (for a pasted jar or a cookie file), and whether it warned that they
    /// no longer sign in.
    pub async fn extract_reporting(
        &self,
        video_id: &str,
        context: &ExtractContext,
    ) -> (Result<ExtractedVideo, ExtractError>, CookieReport) {
        let mut report = CookieReport::default();
        let result = self.run_extraction(video_id, context, &mut report).await;
        (result, report)
    }

    async fn run_extraction(
        &self,
        video_id: &str,
        context: &ExtractContext,
        report: &mut CookieReport,
    ) -> Result<ExtractedVideo, ExtractError> {
        if !is_video_id(video_id) {
            return Err(ExtractError::InvalidVideoId(video_id.to_string()));
        }
        let _permit = self
            .permits
            .acquire()
            .await
            .map_err(|error| ExtractError::Spawn(error.to_string()))?;

        let cookies = RunCookies::prepare(context.cookies.as_ref())?;
        let args = extract_args(video_id, context, cookies.arg())?;
        log::debug!(
            "extract: running '{}' for {video_id}",
            self.runner.program()
        );
        let output = self.runner.run(&args, self.timeout).await;
        report.rewritten = cookies.rewritten();
        // The cookie file goes as soon as the run is over.
        drop(cookies);
        let output = output.map_err(Self::run_error)?;
        if context.cookies.is_some() && classify::cookies_rejected(&output.stderr) {
            log::debug!("extract: yt-dlp said the YouTube cookies are no longer valid");
            report.cookies_rejected = true;
        }

        if !output.success() {
            let error = classify::classify(&output.stderr, output.exit_code);
            log::debug!("extract: {video_id} failed: {error}");
            return Err(error);
        }
        let video = json::parse(&output.stdout)?;
        if video.metadata.id != video_id {
            return Err(ExtractError::InvalidOutput(format!(
                "asked for video {video_id}, got {}",
                video.metadata.id
            )));
        }
        Ok(video)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use moosicbox_youtube_models::auth::BrowserCookies;
    use pretty_assertions::assert_eq;

    use super::*;

    fn strings(args: &[OsString]) -> Vec<String> {
        args.iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn anonymous_args_only_name_the_video() {
        let args =
            extract_args("SkVqJ1SGeL0", &ExtractContext::default(), CookieArg::None).unwrap();
        assert_eq!(
            strings(&args),
            [
                "-J",
                "--no-playlist",
                "--no-warnings",
                "--ignore-config",
                "--",
                "https://www.youtube.com/watch?v=SkVqJ1SGeL0",
            ]
        );
    }

    #[test]
    fn cookies_po_tokens_and_clients_become_args() {
        let context = ExtractContext {
            cookies: None,
            po_token: PoTokenConfig::Static("mweb.gvs+TOKEN".into()),
            player_clients: vec!["tv".into(), "web_safari".into(), "-web".into()],
        };
        let path = PathBuf::from("/tmp/cookies.txt");
        let args = extract_args("SkVqJ1SGeL0", &context, CookieArg::File(&path)).unwrap();
        // With cookies, yt-dlp's warnings stay on: one says they stopped
        // signing in.
        assert_eq!(
            strings(&args)[..3],
            ["-J", "--no-playlist", "--ignore-config"]
        );
        assert_eq!(
            strings(&args)[3..],
            [
                "--cookies",
                "/tmp/cookies.txt",
                "--extractor-args",
                "youtube:player_client=tv,web_safari,-web;po_token=mweb.gvs+TOKEN",
                "--",
                "https://www.youtube.com/watch?v=SkVqJ1SGeL0",
            ]
        );

        let bare = ExtractContext {
            po_token: PoTokenConfig::Static("TOKEN".into()),
            ..ExtractContext::default()
        };
        let args =
            extract_args("SkVqJ1SGeL0", &bare, CookieArg::Browser("firefox:default")).unwrap();
        assert_eq!(
            strings(&args)[3..],
            [
                "--cookies-from-browser",
                "firefox:default",
                "--extractor-args",
                "youtube:po_token=web.gvs+TOKEN",
                "--",
                "https://www.youtube.com/watch?v=SkVqJ1SGeL0",
            ]
        );

        // A bare standard-base64 token with `+` in it still gets the context.
        let base64 = ExtractContext {
            po_token: PoTokenConfig::Static("Mn+aB/c=".into()),
            ..ExtractContext::default()
        };
        let args = extract_args("SkVqJ1SGeL0", &base64, CookieArg::None).unwrap();
        assert_eq!(
            strings(&args)[4..],
            [
                "--extractor-args",
                "youtube:po_token=web.gvs+Mn+aB/c=",
                "--",
                "https://www.youtube.com/watch?v=SkVqJ1SGeL0",
            ]
        );

        let provider = ExtractContext {
            po_token: "PROVIDER_URL:http://127.0.0.1:4416".parse().unwrap(),
            player_clients: vec!["tv".into()],
            ..ExtractContext::default()
        };
        let args = extract_args("SkVqJ1SGeL0", &provider, CookieArg::None).unwrap();
        assert_eq!(
            strings(&args)[4..],
            [
                "--extractor-args",
                "youtube:player_client=tv",
                "--extractor-args",
                "youtubepot-bgutilhttp:base_url=http://127.0.0.1:4416/",
                "--",
                "https://www.youtube.com/watch?v=SkVqJ1SGeL0",
            ]
        );
    }

    #[test]
    fn args_reject_what_would_break_them() {
        let context = ExtractContext::default();
        for id in ["", "https://evil.example/x", "SkVqJ1SGeL", "SkVqJ1SGe 0"] {
            assert_eq!(
                extract_args(id, &context, CookieArg::None),
                Err(ExtractError::InvalidVideoId(id.into()))
            );
        }
        for client in ["", "tv;po_token=x", "tv,web", "a b", "-"] {
            let context = ExtractContext {
                player_clients: vec![client.into()],
                ..ExtractContext::default()
            };
            assert!(
                matches!(
                    extract_args("SkVqJ1SGeL0", &context, CookieArg::None),
                    Err(ExtractError::InvalidSetting(_))
                ),
                "{client}"
            );
        }
        for token in ["a;b", "a,b", "a b", "web:x", ""] {
            let context = ExtractContext {
                po_token: PoTokenConfig::Static(token.into()),
                ..ExtractContext::default()
            };
            let error = extract_args("SkVqJ1SGeL0", &context, CookieArg::None).unwrap_err();
            assert!(matches!(error, ExtractError::InvalidSetting(_)), "{token}");
            if !token.is_empty() {
                assert!(!error.to_string().contains(token), "{error}");
            }
        }
        let context = ExtractContext {
            po_token: "PROVIDER_URL:http://pot.example/a;b".parse().unwrap(),
            ..ExtractContext::default()
        };
        assert!(matches!(
            extract_args("SkVqJ1SGeL0", &context, CookieArg::None),
            Err(ExtractError::InvalidSetting(_))
        ));
    }

    #[test]
    fn run_cookies_are_private_temporary_copies() {
        assert!(matches!(
            RunCookies::prepare(None).unwrap(),
            RunCookies::None
        ));

        let browser = CookieSource::Browser {
            browser: "chrome+gnomekeyring:Profile 1"
                .parse::<BrowserCookies>()
                .unwrap(),
        };
        let prepared = RunCookies::prepare(Some(&browser)).unwrap();
        assert_eq!(
            prepared.arg(),
            CookieArg::Browser("chrome+GNOMEKEYRING:Profile 1")
        );

        let jar = "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tsecret\n";
        let prepared = RunCookies::prepare(Some(&CookieSource::Netscape {
            contents: jar.into(),
        }))
        .unwrap();
        let CookieArg::File(path) = prepared.arg() else {
            panic!("{prepared:?}");
        };
        let path = path.to_path_buf();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), jar);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o077, 0, "{mode:o}");
        }
        drop(prepared);
        assert!(!path.exists());

        // A cookie file is copied, so yt-dlp never rewrites the original.
        let original = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(original.path(), jar).unwrap();
        let prepared = RunCookies::prepare(Some(&CookieSource::File {
            path: original.path().to_path_buf(),
        }))
        .unwrap();
        let CookieArg::File(copy) = prepared.arg() else {
            panic!("{prepared:?}");
        };
        assert_ne!(copy, original.path());
        assert_eq!(std::fs::read_to_string(copy).unwrap(), jar);

        let missing = RunCookies::prepare(Some(&CookieSource::File {
            path: "/nonexistent/moosicbox/cookies.txt".into(),
        }))
        .unwrap_err();
        assert!(
            matches!(&missing, ExtractError::Cookies(message) if message.contains("/nonexistent/moosicbox/cookies.txt")),
            "{missing:?}"
        );
    }
}
