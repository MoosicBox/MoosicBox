//! Keeping a signed-in session alive, and noticing when it dies.
//!
//! * Rotated cookies: the `Set-Cookie` headers of `InnerTube` responses and
//!   the jar yt-dlp rewrites after each run are merged into the profile's
//!   live jar ([`LiveJar`]), which requests use from then on. A changed jar
//!   is saved [`COOKIE_SAVE_DELAY`] later (one save for a burst of changes):
//!   a stored jar back into the profile database (sealed with the key), a
//!   cookie file back into the file. A jar from the config file or the
//!   environment, and a browser's (re-exported every
//!   [`super::BROWSER_JAR_LIFETIME`]), are kept current in memory only.
//! * Health ([`AuthHealth`]): a signed-in request answered signed out, a
//!   `LOGIN_REQUIRED` player answer, yt-dlp saying the cookies are no longer
//!   valid, a jar without (or with expired) session cookies, and a revoked
//!   or expired OAuth sign-in each flip the profile to
//!   [`AuthHealth::NeedsReconnect`], stored so it survives a restart. A
//!   signed-in response or a new sign-in clears it. Each change is told to
//!   the [`HealthListener`]s (the server sends it to its websocket
//!   clients).
//!
//! Nothing here logs a cookie value.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock, atomic::Ordering},
    time::Duration,
};

use moosicbox_youtube_models::{
    auth::{AuthMode, CookieSource},
    health::{AuthHealth, AuthHealthEvent, ReconnectReason},
};

use super::{YoutubeAuth, YoutubeAuthError, unix_now};
use crate::{
    db::{save_youtube_auth_health, save_youtube_rotated_cookies},
    extract::CookieReport,
    innertube::{
        auth::{CookieJar, ResponseReport, SessionSignal},
        cookies::{CookieChange, LOGIN_INFO, SessionCookies},
    },
};

/// How long after the jar changes it is saved: changes arriving meanwhile
/// are saved with it.
pub const COOKIE_SAVE_DELAY: Duration = Duration::from_secs(10);

/// Hears each change of a profile's sign-in health.
pub type HealthListener = Arc<dyn Fn(&AuthHealthEvent) + Send + Sync>;

/// The health listeners every profile's sign-in shares.
#[derive(Clone, Default)]
pub struct HealthListeners(Arc<RwLock<Vec<HealthListener>>>);

impl std::fmt::Debug for HealthListeners {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("HealthListeners")
            .field(&self.0.read().unwrap_or_else(PoisonError::into_inner).len())
            .finish()
    }
}

impl HealthListeners {
    /// Adds `listener`: it hears every change from now on, of every profile
    /// sharing these listeners.
    pub fn add(&self, listener: HealthListener) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .push(listener);
    }

    fn notify(&self, event: &AuthHealthEvent) {
        let listeners = self
            .0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        for listener in listeners {
            listener(event);
        }
    }
}

/// Where a live jar came from, which decides where its changes are saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum JarOrigin {
    /// The profile database's jar: saved back there, sealed
    Stored,
    /// A cookie file: written back into the file
    File(PathBuf),
    /// A jar from the config file or the environment: kept in memory
    Config,
}

/// A cookie jar kept current with what `YouTube` and yt-dlp rotate.
pub(super) struct LiveJar {
    origin: JarOrigin,
    /// The text it was read from, or last saved as: the source still says
    /// this while nobody else replaced the jar.
    base: String,
    jar: CookieJar,
    /// Whether it had `LOGIN_INFO` when it was read, so losing it shows the
    /// session ended.
    had_login_info: bool,
    /// Whether it changed since it was read or saved.
    dirty: bool,
    /// Whether a save is waiting to run.
    save_scheduled: bool,
}

/// Why a jar's cookies show its session ended, if they do.
fn jar_trouble(jar: &CookieJar, had_login_info: bool, now: u64) -> Option<ReconnectReason> {
    match jar.session(now) {
        SessionCookies::Missing => Some(ReconnectReason::SessionCookiesMissing),
        SessionCookies::Expired => Some(ReconnectReason::SessionCookiesExpired),
        SessionCookies::SignedIn
            if had_login_info && !jar.has_cookie(LOGIN_INFO, CookieJar::YOUTUBE_HOST) =>
        {
            Some(ReconnectReason::SignedOut)
        }
        SessionCookies::SignedIn => None,
    }
}

/// Writes `contents` over the cookie file `path`: a private (`0600`) file
/// next to it, renamed over it. A symlinked cookie file stays a symlink: the
/// file it points to is replaced. A temporary file left behind earlier is
/// removed first, so the new one is created fresh (never through a link, and
/// never keeping an old file's permissions).
fn write_cookie_file(path: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write as _;

    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".moosicbox-tmp");
    let temporary = path.with_file_name(name);
    match std::fs::remove_file(&temporary) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(&temporary).and_then(|mut file| {
        file.write_all(contents.as_bytes())?;
        file.sync_all()
    });
    match written.and_then(|()| std::fs::rename(&temporary, &path)) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(&temporary);
            Err(e)
        }
    }
}

impl YoutubeAuth {
    // -- Health ---------------------------------------------------------------

    /// Whether the sign-in still works.
    #[must_use]
    pub fn health(&self) -> AuthHealth {
        *self
            .inner
            .health
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes `update(current)` the sign-in's health: stored, and told to the
    /// listeners, when it changed. Updates run one at a time.
    async fn update_health(&self, update: impl FnOnce(AuthHealth) -> AuthHealth + Send) {
        let _serial = self.inner.health_lock.lock().await;
        let health = {
            let mut current = self
                .inner
                .health
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let health = update(*current);
            if *current == health {
                return;
            }
            *current = health;
            health
        };
        match health {
            AuthHealth::Ok => log::info!("The YouTube sign-in works again"),
            AuthHealth::NeedsReconnect { reason, .. } => {
                log::warn!("The YouTube sign-in needs reconnecting: {reason}");
            }
        }
        if let Err(e) = save_youtube_auth_health(&self.inner.db, &health).await {
            log::warn!("Couldn't store the YouTube sign-in health: {e}");
        }
        if let Some(profile) = &self.inner.options.profile {
            self.inner.options.listeners.notify(&AuthHealthEvent {
                profile: profile.clone(),
                health,
            });
        }
    }

    /// Notes that the sign-in stopped working because of `reason` (nothing
    /// while anonymous: there is no sign-in to lose).
    pub(super) async fn broken(&self, reason: ReconnectReason) {
        if self.mode() == AuthMode::Anonymous {
            return;
        }
        let now = unix_now();
        self.update_health(|health| health.broken(reason, now))
            .await;
    }

    /// Notes that the sign-in works.
    pub(super) async fn healthy(&self) {
        self.update_health(|_| AuthHealth::Ok).await;
    }

    /// Why the jar requests use now shows its session ended, if it does.
    fn current_jar_trouble(&self) -> Option<ReconnectReason> {
        let now = unix_now();
        if self.mode() == AuthMode::BrowserCookies {
            return self
                .inner
                .browser_jar
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .and_then(|exported| jar_trouble(&exported.jar, exported.had_login_info, now));
        }
        self.with_live(|live| {
            live.as_ref()
                .and_then(|live| jar_trouble(&live.jar, live.had_login_info, now))
        })
    }

    /// A new sign-in (or a sign-out): the old session's live jar, pending
    /// rotations, account, account client, health, and a failed phone
    /// sign-in no longer apply.
    pub(super) async fn signed_in_anew(&self) {
        self.inner.session_epoch.fetch_add(1, Ordering::SeqCst);
        self.with_live(Option::take);
        self.set_device_failure(None);
        // A new token may work through another client
        self.remember_account_client(None).await;
        self.healthy().await;
    }

    /// Counts sign-ins: it changes when the profile signs in anew or out,
    /// not when cookies rotate. What was extracted with one session's
    /// cookies stays valid for the session.
    #[must_use]
    pub fn session_epoch(&self) -> u64 {
        self.inner.session_epoch.load(Ordering::SeqCst)
    }

    /// Notes what `jar`'s cookies say about the session.
    pub(super) async fn check_jar(&self, jar: &CookieJar, had_login_info: bool) {
        if let Some(reason) = jar_trouble(jar, had_login_info, unix_now()) {
            self.broken(reason).await;
        }
    }

    /// Hears what an `InnerTube` response said about the credentials it was
    /// sent with: merges the cookies it rotated, and notes the session's
    /// health.
    ///
    /// The answer's signal comes first: cookies it cleared break the
    /// session for the requests after it, even when it was signed in. A
    /// signed-in answer doesn't clear what the jar itself shows (the next
    /// request would break it again).
    pub(super) async fn hear(&self, report: ResponseReport) {
        match report.session {
            SessionSignal::SignedIn if self.current_jar_trouble().is_none() => {
                self.healthy().await;
            }
            SessionSignal::SignedIn | SessionSignal::Unknown => {}
            SessionSignal::SignedOut => self.broken(ReconnectReason::SignedOut).await,
            SessionSignal::LoginRequired => self.broken(ReconnectReason::LoginRequired).await,
        }
        if !report.cookie_changes.is_empty() {
            self.merge_cookies(report.cookie_changes).await;
        }
    }

    // -- The live jar ---------------------------------------------------------

    /// Runs `f` on the live jar, holding its lock only for `f`.
    fn with_live<R>(&self, f: impl FnOnce(&mut Option<LiveJar>) -> R) -> R {
        f(&mut self
            .inner
            .live_jar
            .lock()
            .unwrap_or_else(PoisonError::into_inner))
    }

    /// The live jar of a jar read from `origin` as `base`: the one kept
    /// current while the source still says `base`, else `base` read anew.
    pub(super) async fn live_jar(
        &self,
        origin: JarOrigin,
        base: String,
    ) -> Result<CookieJar, YoutubeAuthError> {
        let (jar, had_login_info) = self.with_live(|live| match live {
            Some(current) if current.origin == origin && current.base == base => {
                Ok::<_, YoutubeAuthError>((current.jar.clone(), current.had_login_info))
            }
            _ => {
                let jar = CookieJar::parse(&base)?;
                let had_login_info = jar.has_cookie(LOGIN_INFO, CookieJar::YOUTUBE_HOST);
                *live = Some(LiveJar {
                    origin,
                    base,
                    jar: jar.clone(),
                    had_login_info,
                    dirty: false,
                    save_scheduled: false,
                });
                Ok((jar, had_login_info))
            }
        })?;
        self.check_jar(&jar, had_login_info).await;
        Ok(jar)
    }

    /// Merges `changes` into the jar requests use now (the live jar, or a
    /// browser's exported one), saves it later if it is saved anywhere, and
    /// notes what the result says about the session.
    pub(super) async fn merge_cookies(&self, changes: Vec<CookieChange>) {
        let now = unix_now();
        if self.mode() == AuthMode::BrowserCookies {
            let merged = self
                .inner
                .browser_jar
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_mut()
                .and_then(|exported| {
                    exported
                        .jar
                        .apply_all(changes, now)
                        .then(|| (exported.jar.clone(), exported.had_login_info))
                });
            if let Some((jar, had_login_info)) = merged {
                log::debug!("Merged rotated YouTube cookies into the browser's jar");
                self.check_jar(&jar, had_login_info).await;
            }
            return;
        }

        let merged = self.with_live(|live| {
            let live = live.as_mut()?;
            if !live.jar.apply_all(changes, now) {
                return None;
            }
            live.dirty = true;
            let schedule = live.origin != JarOrigin::Config && !live.save_scheduled;
            if schedule {
                live.save_scheduled = true;
            }
            Some((live.jar.clone(), live.had_login_info, schedule))
        });
        let Some((jar, had_login_info, schedule)) = merged else {
            return;
        };
        if schedule {
            self.schedule_save();
        }
        log::debug!("Merged rotated YouTube cookies");
        self.check_jar(&jar, had_login_info).await;
    }

    /// Saves the live jar [`COOKIE_SAVE_DELAY`] from now.
    fn schedule_save(&self) {
        let inner = Arc::downgrade(&self.inner);
        let delay = self.inner.options.cookie_save_delay;
        switchy_async::task::spawn(async move {
            switchy_async::time::sleep(delay).await;
            let Some(inner) = inner.upgrade() else {
                return;
            };
            if let Err(e) = (Self { inner }).save_rotated_cookies().await {
                log::warn!("Couldn't save the rotated YouTube cookies: {e}");
            }
        });
    }

    /// Saves the live jar's changes now, where it came from: the profile
    /// database (sealed with the key) or the cookie file. Answers whether
    /// anything was saved: nothing is when nothing changed, when the jar is
    /// kept in memory only, when it is empty, or when its source was
    /// replaced meanwhile (a new sign-in, a new cookie file).
    ///
    /// # Errors
    ///
    /// * If the stored settings can't be read, or the jar saved
    /// * If the cookie file can't be read or written
    pub async fn save_rotated_cookies(&self) -> Result<bool, YoutubeAuthError> {
        let _serial = self.inner.save_lock.lock().await;
        let pending = self.with_live(|live| {
            let live = live.as_mut().filter(|live| live.dirty)?;
            live.save_scheduled = false;
            (live.origin != JarOrigin::Config && !live.jar.is_empty()).then(|| {
                (
                    live.origin.clone(),
                    live.base.clone(),
                    live.jar.to_netscape(),
                )
            })
        });
        let Some((origin, base, contents)) = pending else {
            return Ok(false);
        };

        match &origin {
            JarOrigin::Stored => {
                let stored = self.row().await?.settings.cookies;
                if stored
                    != Some(CookieSource::Netscape {
                        contents: base.clone(),
                    })
                {
                    return Ok(false);
                }
                save_youtube_rotated_cookies(
                    &self.inner.db,
                    self.key(),
                    &CookieSource::Netscape {
                        contents: contents.clone(),
                    },
                )
                .await?;
            }
            JarOrigin::File(path) => {
                let file_error = |source| YoutubeAuthError::CookieFile {
                    path: path.display().to_string(),
                    source,
                };
                if std::fs::read_to_string(path).map_err(file_error)? != base {
                    return Ok(false);
                }
                write_cookie_file(path, &contents).map_err(|source| {
                    YoutubeAuthError::CookieFileWrite {
                        path: path.display().to_string(),
                        source,
                    }
                })?;
            }
            JarOrigin::Config => return Ok(false),
        }
        log::debug!("Saved the rotated YouTube cookies");

        let reschedule = self.with_live(|live| match live.as_mut() {
            Some(live) if live.origin == origin && live.base == base => {
                live.base = contents;
                live.dirty = live.jar.to_netscape() != live.base;
                let reschedule = live.dirty && !live.save_scheduled;
                if reschedule {
                    live.save_scheduled = true;
                }
                reschedule
            }
            _ => false,
        });
        if reschedule {
            self.schedule_save();
        }
        Ok(true)
    }

    // -- yt-dlp ---------------------------------------------------------------

    /// The cookies yt-dlp should run with for `source` (the extraction
    /// context's): a jar source's live jar (with what was rotated since it
    /// was saved), or the source as it is. Also answers the jar given and
    /// the [`Self::session_epoch`], for [`Self::extraction_finished`].
    ///
    /// # Errors
    ///
    /// * If the stored settings can't be read
    /// * If the cookie file can't be read, or the jar parsed
    pub async fn extraction_cookies(
        &self,
        source: Option<&CookieSource>,
    ) -> Result<ExtractionCookies, YoutubeAuthError> {
        let epoch = self.session_epoch();
        let Some(source @ (CookieSource::Netscape { .. } | CookieSource::File { .. })) = source
        else {
            return Ok(ExtractionCookies {
                source: source.cloned(),
                given: None,
                epoch,
            });
        };
        let stored = self.row().await?.settings.cookies;
        let jar = self.source_jar(source, stored.as_ref()).await?;
        Ok(ExtractionCookies {
            source: Some(CookieSource::Netscape {
                contents: jar.to_netscape(),
            }),
            given: Some(jar),
            epoch,
        })
    }

    /// Hears how a yt-dlp run given `cookies` went: merges the jar it
    /// rewrote, and notes when it said the cookies are no longer valid.
    /// A run from before a new sign-in is ignored.
    pub async fn extraction_finished(&self, cookies: ExtractionCookies, report: CookieReport) {
        if cookies.epoch != self.session_epoch() {
            return;
        }
        if let (Some(given), Some(rewritten)) = (&cookies.given, &report.rewritten) {
            let changes = given.changes_to(rewritten);
            if !changes.is_empty() {
                log::debug!("yt-dlp changed {} YouTube cookie(s)", changes.len());
                self.merge_cookies(changes).await;
            }
        }
        if report.cookies_rejected {
            self.broken(ReconnectReason::ExtractorSignedOut).await;
        }
    }
}

/// The cookies a yt-dlp run is given ([`YoutubeAuth::extraction_cookies`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractionCookies {
    /// The cookie source to run with: a jar source's live jar, or a browser
    /// profile
    pub source: Option<CookieSource>,
    /// The jar given, to compare with what yt-dlp rewrites
    pub given: Option<CookieJar>,
    /// The sign-in it belongs to ([`YoutubeAuth::session_epoch`])
    pub epoch: u64,
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    const NOW: u64 = 1_700_000_000;

    fn jar(contents: &str) -> CookieJar {
        CookieJar::parse(contents).unwrap()
    }

    #[test]
    fn jar_trouble_names_missing_expired_and_cleared_sessions() {
        let signed_in = jar(".youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tx\n\
                             .youtube.com\tTRUE\t/\tTRUE\t1900000000\tLOGIN_INFO\ty\n");
        assert_eq!(jar_trouble(&signed_in, true, NOW), None);
        assert_eq!(
            jar_trouble(&signed_in, true, 1_950_000_000),
            Some(ReconnectReason::SessionCookiesExpired)
        );
        assert_eq!(
            jar_trouble(
                &jar(".youtube.com\tTRUE\t/\tFALSE\t0\tPREF\tz\n"),
                false,
                NOW
            ),
            Some(ReconnectReason::SessionCookiesMissing)
        );

        let cleared = jar(".youtube.com\tTRUE\t/\tTRUE\t1900000000\tSAPISID\tx\n");
        assert_eq!(
            jar_trouble(&cleared, true, NOW),
            Some(ReconnectReason::SignedOut),
            "YouTube cleared LOGIN_INFO"
        );
        assert_eq!(
            jar_trouble(&cleared, false, NOW),
            None,
            "a jar that never had LOGIN_INFO still signs in"
        );
    }

    #[test]
    fn cookie_files_are_replaced_privately() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cookies.txt");
        std::fs::write(&path, "old").unwrap();

        write_cookie_file(&path, "new").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }

        let missing = dir.path().join("missing").join("cookies.txt");
        assert!(write_cookie_file(&missing, "new").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_stale_temporary_file_doesnt_leak_its_permissions() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cookies.txt");
        std::fs::write(&path, "old").unwrap();
        let stale = dir.path().join("cookies.txt.moosicbox-tmp");
        std::fs::write(&stale, "stale").unwrap();
        std::fs::set_permissions(&stale, std::fs::Permissions::from_mode(0o644)).unwrap();

        write_cookie_file(&path, "new").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(!stale.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_temporary_symlink_is_never_written_through() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("cookies.txt");
        std::fs::write(&path, "old").unwrap();
        let elsewhere = dir.path().join("elsewhere.txt");
        std::fs::write(&elsewhere, "untouched").unwrap();
        std::os::unix::fs::symlink(&elsewhere, dir.path().join("cookies.txt.moosicbox-tmp"))
            .unwrap();

        write_cookie_file(&path, "new").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(std::fs::read_to_string(&elsewhere).unwrap(), "untouched");
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_cookie_file_stays_a_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real-cookies.txt");
        std::fs::write(&target, "old").unwrap();
        let link = dir.path().join("cookies.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        write_cookie_file(&link, "new").unwrap();

        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "new");
    }
}
